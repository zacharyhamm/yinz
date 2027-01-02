/** Remove worktrees and branches whose commits are all in the target branch. @module */
import { z } from "npm:zod@4.6.7";
import {
    Context,
    exec,
    git,
    LockTimeout,
    withCheckoutLock,
    withFileLock,
} from "./_lib/checkout.ts";

const Args = z.object({
    targetBranch: z.string().min(1).refine((v) => !v.startsWith("-"), {
        message: "must not start with a dash",
    }).default("main"),
    dryRun: z.boolean().default(false),
});
const Reason = z.enum([
    "unique-commits",
    "uncommitted-changes",
    "operation-in-progress",
    "in-use",
    "in-use-unknown",
    "locked",
    "busy",
    "lifecycle-owned",
    "checked-out",
    "target-branch",
    "symbolic-ref",
]);
const Commit = z.object({ sha: z.string(), subject: z.string() });
const Changes = z.object({
    staged: z.number().int(),
    unstaged: z.number().int(),
    untracked: z.number().int(),
    conflicted: z.number().int(),
    files: z.array(z.string()),
});
const User = z.object({
    pid: z.number().int(),
    command: z.string(),
    cwd: z.string(),
});
export const Entry = z.object({
    worktree: z.string().nullable(),
    branch: z.string().nullable(),
    head: z.string(),
    action: z.enum(["removed", "would-remove", "kept", "failed"]),
    reasons: z.array(Reason),
    commits: z.array(Commit),
    changes: Changes.nullable(),
    operations: z.array(z.string()),
    users: z.array(User),
    error: z.string().nullable(),
});
export const Result = z.object({
    repo: z.string(),
    targetBranch: z.string(),
    target: z.string(),
    dryRun: z.boolean(),
    inUseCheck: z.enum(["proc", "lsof", "unavailable"]),
    stale: z.array(z.string()),
    entries: z.array(Entry),
});
type Entry = z.infer<typeof Entry>;
type User = z.infer<typeof User>;
type Protected = Map<string, z.infer<typeof Reason>>;
type Listed = {
    path: string;
    head: string;
    branch: string | null;
    locked: boolean;
    prunable: boolean;
};

/** `git worktree list --porcelain -z`; the first record is the primary checkout. */
async function worktrees(c: Context, repo: string) {
    const records: Listed[] = [];
    let current: Listed | null = null;
    for (
        const field of (await git(c, repo, [
            "worktree",
            "list",
            "--porcelain",
            "-z",
        ])).split("\0")
    ) {
        if (field === "") {
            if (current) records.push(current);
            current = null;
            continue;
        }
        const [key, ...rest] = field.split(" ");
        const value = rest.join(" ");
        if (key === "worktree") {
            current = {
                path: value,
                head: "",
                branch: null,
                locked: false,
                prunable: false,
            };
        } else if (!current) continue;
        else if (key === "HEAD") current.head = value;
        else if (key === "branch") {
            current.branch = shortName(value);
        } else if (key === "locked") current.locked = true;
        else if (key === "prunable") current.prunable = true;
    }
    if (current) records.push(current);
    return records;
}

/** Every readable process working directory; Swamp's runtime cannot read /proc itself. */
async function cwdUsers(c: Context) {
    const users: User[] = [];
    try {
        if (Deno.build.os === "linux") {
            const cwds = await exec(c, "/", [
                "find",
                "/proc",
                "-mindepth",
                "2",
                "-maxdepth",
                "2",
                "-name",
                "cwd",
                "-printf",
                "%h\\0%l\\0",
            ]);
            const commands = new Map(
                (await exec(c, "/", ["ps", "-e", "-o", "pid=,comm="])).stdout
                    .split("\n").flatMap((line) => {
                        const m = line.match(/^\s*(\d+) (.*)$/);
                        return m ? [[Number(m[1]), m[2]] as const] : [];
                    }),
            );
            const fields = cwds.stdout.split("\0");
            for (let i = 0; i + 1 < fields.length; i += 2) {
                // Unreadable links (other users' processes) print empty.
                if (!fields[i + 1]) continue;
                const pid = Number(fields[i].slice("/proc/".length));
                users.push({
                    pid,
                    command: commands.get(pid) ?? "",
                    cwd: fields[i + 1],
                });
            }
            if (users.length) return { check: "proc" as const, users };
        } else {
            const r = await exec(c, "/", [
                "lsof",
                "-nP",
                "-d",
                "cwd",
                "-F",
                "pcn",
            ]);
            let user: Partial<User> = {};
            for (const line of r.stdout.split("\n")) {
                if (line[0] === "p") user = { pid: Number(line.slice(1)) };
                else if (line[0] === "c") user.command = line.slice(1);
                else if (line[0] === "n" && user.pid) {
                    users.push(
                        User.parse({
                            command: "",
                            ...user,
                            cwd: line.slice(1),
                        }),
                    );
                }
            }
            if (users.length) return { check: "lsof" as const, users };
        }
    } catch {
        // The tool is missing or printed undecodable paths.
    }
    return { check: "unavailable" as const, users: [] };
}

/** Null when undetectable, so worktrees stay rather than lose a running process. */
async function scanUsers(c: Context) {
    const scan = await cwdUsers(c);
    return scan.check === "unavailable" ? null : scan.users;
}

const shortName = (ref: string) => ref.replace(/^refs\/heads\//, "");

/** Every local branch, and the ones to keep even when they hold no work. */
async function branches(c: Context, repo: string, targetBranch: string) {
    const heads = (await git(c, repo, [
        "for-each-ref",
        "--format=%(refname)%00%(objectname)%00%(symref)",
        "refs/heads/",
    ])).split("\n").filter(Boolean).map((line) => {
        const [ref, head, symref] = line.split("\0");
        return { branch: shortName(ref), head, pointsTo: shortName(symref) };
    });
    const target = heads.find((b) => b.branch === targetBranch);
    if (!target) throw new Error(`no local branch named ${targetBranch}`);
    const kept: Protected = new Map();
    // Git lists a checkout of a symbolic branch under the branch it points to,
    // so neither can be deleted without risking a checkout on a missing branch.
    for (const { branch, pointsTo } of heads) {
        if (!pointsTo) continue;
        kept.set(branch, "symbolic-ref");
        kept.set(pointsTo, "symbolic-ref");
    }
    kept.set(targetBranch, "target-branch");
    if (target.pointsTo) kept.set(target.pointsTo, "target-branch");
    return { heads, kept };
}

const CONFLICTS = new Set(["DD", "AU", "UD", "UA", "DU", "AA", "UU"]);
function changes(status: string) {
    const counts = { staged: 0, unstaged: 0, untracked: 0, conflicted: 0 };
    const files: string[] = [];
    const fields = status.split("\0");
    for (let i = 0; i < fields.length; i++) {
        const entry = fields[i];
        if (entry.length < 4) continue;
        const x = entry[0], y = entry[1];
        // Renames and copies carry their source path in the next field.
        if (x === "R" || x === "C") i++;
        files.push(entry.slice(3));
        if (x === "?") counts.untracked++;
        else if (CONFLICTS.has(x + y)) counts.conflicted++;
        else {
            if (x !== " ") counts.staged++;
            if (y !== " ") counts.unstaged++;
        }
    }
    return files.length ? { ...counts, files } : null;
}

const MARKERS = [
    "rebase-merge",
    "rebase-apply",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
];
async function operations(c: Context, checkout: string) {
    const paths = (await git(c, checkout, [
        "rev-parse",
        "--path-format=absolute",
        ...MARKERS.flatMap((m) => ["--git-path", m]),
    ])).split("\n");
    const found = [];
    for (const [i, path] of paths.entries()) {
        try {
            await Deno.lstat(path);
            found.push(MARKERS[i]);
        } catch (e) {
            if (!(e instanceof Deno.errors.NotFound)) throw e;
        }
    }
    return found;
}

/** Commits on `head` that are neither reachable from nor patch-equivalent to `target`. */
async function uniqueCommits(
    c: Context,
    repo: string,
    target: string,
    head: string,
) {
    const r = await exec(c, repo, [
        "git",
        "merge-base",
        "--is-ancestor",
        head,
        target,
    ]);
    if (r.exitCode === 0) return [];
    if (r.exitCode !== 1) {
        throw new Error(`git merge-base failed (${r.exitCode}): ${r.stderr}`);
    }
    const log = await git(c, repo, [
        "log",
        "--right-only",
        "--cherry-pick",
        "--format=%H%x1f%s",
        `${target}...${head}`,
        "--",
    ]);
    return log.split("\n").filter(Boolean).map((line) => {
        const [sha, subject] = line.split("\x1f");
        return { sha, subject };
    });
}

function entry(fields: Partial<Entry> & Pick<Entry, "head">): Entry {
    return {
        worktree: null,
        branch: null,
        action: "kept",
        reasons: [],
        commits: [],
        changes: null,
        operations: [],
        users: [],
        error: null,
        ...fields,
    };
}

async function inspectWorktree(
    c: Context,
    repo: string,
    target: string,
    kept: Protected,
    listed: Listed,
    users: User[] | null,
) {
    const path = await Deno.realPath(listed.path);
    const head = await git(c, path, ["rev-parse", "--verify", "HEAD^{commit}"]);
    const status = await git(c, path, [
        "--no-optional-locks",
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ]);
    const result = entry({
        worktree: listed.path,
        branch: listed.branch,
        head,
        commits: await uniqueCommits(c, repo, target, head),
        changes: changes(status),
        operations: await operations(c, path),
        users: (users ?? []).filter((u) =>
            u.cwd === path || u.cwd.startsWith(path + "/")
        ),
    });
    if (result.commits.length) result.reasons.push("unique-commits");
    if (result.changes) result.reasons.push("uncommitted-changes");
    if (result.operations.length) {
        result.reasons.push("operation-in-progress");
    }
    if (result.users.length) result.reasons.push("in-use");
    if (!users) result.reasons.push("in-use-unknown");
    if (listed.locked) result.reasons.push("locked");
    // The target contains all its own commits, so nothing above keeps it.
    const reason = listed.branch && kept.get(listed.branch);
    if (reason) result.reasons.push(reason);
    return result;
}

async function deleteBranch(c: Context, repo: string, e: Entry) {
    // Compare-and-delete: a branch that moved since inspection stays.
    // If it became symbolic since, --no-deref spares the one it points to.
    await git(c, repo, [
        "update-ref",
        "--no-deref",
        "-d",
        "refs/heads/" + e.branch,
        e.head,
    ]);
    await exec(c, repo, [
        "git",
        "config",
        "--remove-section",
        "branch." + e.branch,
    ]);
}

async function removeWorktree(
    c: Context,
    repo: string,
    target: string,
    kept: Protected,
    e: Entry,
    listed: Listed,
    deleteItsBranch: boolean,
) {
    await withCheckoutLock(c, listed.path, async () => {
        const again = await inspectWorktree(
            c,
            repo,
            target,
            kept,
            listed,
            await scanUsers(c),
        );
        if (again.head !== e.head || again.reasons.length) {
            Object.assign(e, again);
            return;
        }
        await git(c, repo, ["worktree", "remove", listed.path]);
        e.action = "removed";
    });
    if (e.action === "removed" && e.branch && deleteItsBranch) {
        await deleteBranch(c, repo, e);
    }
}

// Match read_owners in scripts/issue_lifecycle/git_ops.py. Start claims
// reserve only the canonical path. Prepared claims also reserve a branch.
const Owner = z.object({
    issueKey: z.string().min(1),
    worktree: z.string().startsWith("/"),
    branch: z.string().min(1).optional(),
    pending: z.literal(true).optional(),
    cleanupId: z.string().optional(),
    bootstrapAttemptId: z.string().regex(
        /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/,
    ).optional(),
}).refine((o) =>
    (!o.pending || !o.branch) &&
    (o.cleanupId === undefined || !!o.branch) &&
    (!o.bootstrapAttemptId || (!!o.branch && o.cleanupId === undefined))
);

async function readOwners(directory: string) {
    let contents;
    try {
        contents = await Deno.readTextFile(`${directory}/worktree-owners.json`);
    } catch (error) {
        if (error instanceof Deno.errors.NotFound) return [];
        throw error;
    }
    return z.object({ owners: z.array(Owner) }).parse(JSON.parse(contents))
        .owners;
}

function claimed(
    owners: z.infer<typeof Owner>[],
    path: string | null,
    branch: string | null,
) {
    return owners.some((o) => o.worktree === path || o.branch === branch);
}

export async function pruneMerged(
    input: z.input<typeof Args>,
    c: Context,
): Promise<z.infer<typeof Result>> {
    const args = Args.parse(input);
    const configured = String(c.globalArgs.repoPath ?? ".");
    const start = await Deno.realPath(
        configured.startsWith("/") ? configured : `${c.repoDir}/${configured}`,
    );
    await git(c, start, [
        "check-ref-format",
        "refs/heads/" + args.targetBranch,
    ]);
    const target = await git(c, start, [
        "rev-parse",
        "--verify",
        `refs/heads/${args.targetBranch}^{commit}`,
    ]);
    const common = await git(c, start, [
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
    ]);
    const directory = `${common}/yinz-lifecycle`;
    await Deno.mkdir(directory, { recursive: true });
    const lock = `${directory}/worktree-ownership.lock`;
    const { listed, stale, owners } = await withFileLock(c, lock, async () => {
        const owners = await readOwners(directory);
        let listed = await worktrees(c, start);
        const missing = listed.filter((w) => w.prunable && !w.locked);
        // Git prunes all stale records together. Keep the entire batch if
        // even one record belongs to an issue.
        const stale = missing.some((w) => claimed(owners, w.path, w.branch))
            ? []
            : missing.map((w) => w.path);
        if (stale.length && !args.dryRun) {
            c.logger.info("Pruning stale worktree records");
            await git(c, start, ["worktree", "prune"]);
            listed = await worktrees(c, start);
        }
        return { listed, stale, owners };
    });
    const repo = listed[0].path;
    const live = listed.slice(1).filter((w) => !stale.includes(w.path));
    const scan = await cwdUsers(c);
    const users = scan.check === "unavailable" ? null : scan.users;
    const checkedOut = new Set([listed[0], ...live].map((w) => w.branch));

    const { heads, kept } = await branches(c, repo, args.targetBranch);

    c.logger.info("Inspecting worktrees");
    const entries: Entry[] = [];
    const removable = new Map<Entry, Listed>();
    for (const w of live) {
        if (w.prunable) {
            // Locked or protected records whose directory is missing.
            entries.push(entry({
                worktree: w.path,
                branch: w.branch,
                head: w.head,
                reasons: [
                    claimed(owners, w.path, w.branch)
                        ? "lifecycle-owned"
                        : w.locked
                        ? "locked"
                        : "busy",
                ],
            }));
            continue;
        }
        try {
            const e = await inspectWorktree(
                c,
                repo,
                target,
                kept,
                w,
                users,
            );
            entries.push(e);
            if (!e.reasons.length) removable.set(e, w);
        } catch (err) {
            entries.push(entry({
                worktree: w.path,
                branch: w.branch,
                head: w.head,
                action: "failed",
                error: String(err),
            }));
        }
    }

    c.logger.info("Inspecting branches");
    for (const { branch, head } of heads) {
        const reason = kept.get(branch);
        if (reason === "target-branch") continue;
        const primary = listed[0].branch === branch;
        if (checkedOut.has(branch) && !primary) continue;
        try {
            const e = entry({
                worktree: primary ? repo : null,
                branch,
                head,
                commits: await uniqueCommits(c, repo, target, head),
            });
            if (e.commits.length) e.reasons.push("unique-commits");
            if (primary) e.reasons.push("checked-out");
            if (reason) e.reasons.push(reason);
            entries.push(e);
        } catch (err) {
            entries.push(
                entry({ branch, head, action: "failed", error: String(err) }),
            );
        }
    }

    for (const e of entries) {
        if (e.action === "failed" || e.reasons.length) continue;
        try {
            const path = e.worktree && await Deno.realPath(e.worktree);
            if (claimed(owners, path, e.branch)) {
                e.reasons.push("lifecycle-owned");
                continue;
            }
            if (args.dryRun) {
                e.action = "would-remove";
                continue;
            }
            // Inspection can take a while. Recheck claims and checkout
            // identity under the guard, keeping it through ref deletion.
            await withFileLock(c, lock, async () => {
                if (claimed(await readOwners(directory), path, e.branch)) {
                    e.reasons.push("lifecycle-owned");
                    return;
                }
                const current = await worktrees(c, repo);
                const w = removable.get(e);
                if (w) {
                    const now = current.find((item) => item.path === w.path);
                    if (
                        !now || now.branch !== w.branch || now.prunable ||
                        await Deno.realPath(now.path) !== path
                    ) {
                        e.reasons.push("busy");
                        return;
                    }
                    await removeWorktree(
                        c,
                        repo,
                        target,
                        kept,
                        e,
                        now,
                        !current.some((item) =>
                            item !== now && item.branch === e.branch
                        ),
                    );
                } else if (current.some((item) => item.branch === e.branch)) {
                    e.reasons.push("checked-out");
                } else {
                    await deleteBranch(c, repo, e);
                    e.action = "removed";
                }
            });
        } catch (err) {
            if (err instanceof LockTimeout) e.reasons.push("busy");
            else {
                e.action = "failed";
                e.error = String(err);
            }
        }
    }
    return Result.parse({
        repo,
        targetBranch: args.targetBranch,
        target,
        dryRun: args.dryRun,
        inUseCheck: scan.check,
        stale,
        entries,
    });
}

/** Cleanup that keeps every checkout or branch still holding work. */
export const extension = {
    type: "@swamp/git",
    resources: {
        branchCleanup: {
            description:
                "Merged worktrees and branches removed, and the ones kept with the work that kept them",
            schema: Result,
            lifetime: "infinite" as const,
            garbageCollection: 20,
        },
    },
    methods: [{
        prune_merged: {
            description:
                "Remove clean, idle worktrees and branches whose commits are all in the target branch; keep and describe the rest",
            arguments: Args,
            execute: async (input: z.input<typeof Args>, c: Context) => {
                const result = await pruneMerged(input, c);
                return {
                    dataHandles: [
                        await c.writeResource(
                            "branchCleanup",
                            "branch-cleanup",
                            result,
                        ),
                    ],
                };
            },
        },
    }],
};
