/** Remove worktrees and branches whose commits are all in the target branch. @module */
import { z } from "npm:zod@4.3.6";
import { git, locked, LockTimeout } from "./_lib/git_checkout.ts";
import { Context, exec } from "./_lib/workflow.ts";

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
    "checked-out",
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
            current.branch = value.replace(/^refs\/heads\//, "");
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
    return result;
}

async function deleteBranch(c: Context, repo: string, e: Entry) {
    // Compare-and-delete: a branch that moved since inspection stays.
    await git(c, repo, [
        "update-ref",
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
    e: Entry,
    listed: Listed,
    deleteItsBranch: boolean,
) {
    await locked(c, [listed.path], async () => {
        const again = await inspectWorktree(
            c,
            repo,
            target,
            listed,
            await scanUsers(c),
        );
        if (again.head !== e.head || again.reasons.length) {
            Object.assign(e, again);
            return;
        }
        await git(c, repo, ["worktree", "remove", listed.path]);
        e.action = "removed";
    }, { waitSeconds: 5, noticeSeconds: 5 });
    if (e.action === "removed" && e.branch && deleteItsBranch) {
        await deleteBranch(c, repo, e);
    }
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
    let listed = await worktrees(c, start);
    const repo = listed[0].path;
    const stale = listed.filter((w) => w.prunable && !w.locked).map((w) =>
        w.path
    );
    if (stale.length && !args.dryRun) {
        c.logger.info("Pruning stale worktree records");
        await git(c, repo, ["worktree", "prune"]);
        listed = await worktrees(c, repo);
    }
    const live = listed.slice(1).filter((w) => !stale.includes(w.path));
    const scan = await cwdUsers(c);
    const users = scan.check === "unavailable" ? null : scan.users;
    const checkedOut = new Map<string, number>();
    for (const w of [listed[0], ...live]) {
        if (w.branch) {
            checkedOut.set(w.branch, (checkedOut.get(w.branch) ?? 0) + 1);
        }
    }

    c.logger.info("Inspecting worktrees");
    const entries: Entry[] = [];
    const removable = new Map<Entry, Listed>();
    for (const w of live) {
        if (w.prunable) {
            // Locked records whose directory is missing (e.g. unmounted).
            entries.push(entry({
                worktree: w.path,
                branch: w.branch,
                head: w.head,
                reasons: ["locked"],
            }));
            continue;
        }
        try {
            const e = await inspectWorktree(c, repo, target, w, users);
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
    const refs = await git(c, repo, [
        "for-each-ref",
        "--format=%(refname:lstrip=2)%00%(objectname)",
        "refs/heads/",
    ]);
    for (const line of refs.split("\n").filter(Boolean)) {
        const [branch, head] = line.split("\0");
        if (branch === args.targetBranch) continue;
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
            entries.push(e);
        } catch (err) {
            entries.push(
                entry({ branch, head, action: "failed", error: String(err) }),
            );
        }
    }

    for (const e of entries) {
        if (e.action === "failed" || e.reasons.length) continue;
        if (args.dryRun) {
            e.action = "would-remove";
            continue;
        }
        try {
            const w = removable.get(e);
            if (w) {
                await removeWorktree(
                    c,
                    repo,
                    target,
                    e,
                    w,
                    checkedOut.get(e.branch ?? "") === 1,
                );
            } else {
                await deleteBranch(c, repo, e);
                e.action = "removed";
            }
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
