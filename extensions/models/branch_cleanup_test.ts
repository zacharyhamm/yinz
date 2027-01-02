import { extension, pruneMerged, Result } from "./branch_cleanup.ts";
import { render } from "../reports/branch_cleanup.ts";
import {
    Context,
    git as runGit,
    LockTimeout,
    withCheckoutLock,
} from "./_lib/checkout.ts";
import { z } from "npm:zod@4.6.7";

function assert(value: unknown, message = "assertion failed"): asserts value {
    if (!value) throw new Error(message);
}
function equal(actual: unknown, expected: unknown) {
    assert(
        JSON.stringify(actual) === JSON.stringify(expected),
        `Expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`,
    );
}
function context(repoDir: string) {
    const saved = new Map<string, Record<string, unknown>>();
    const c: Context = {
        repoDir,
        globalArgs: { repoPath: "." },
        signal: new AbortController().signal,
        logger: { info() {} },
        readResource: (name) => Promise.resolve(saved.get(name) ?? null),
        writeResource: (spec, name, value) => {
            extension.resources[spec as "branchCleanup"].schema.parse(value);
            saved.set(name, structuredClone(value));
            return Promise.resolve({ name, version: 1 });
        },
    };
    return { c, saved };
}
const git = (c: Context, cwd: string, ...args: string[]) =>
    runGit(c, cwd, args);

Deno.test("checkout locks reject concurrent removal and release on failure", async () => {
    const dir = await Deno.makeTempDir();
    const { c } = context(dir);
    try {
        await git(c, dir, "init", "-q");
        const failure = new Error("inspection failed");
        const result = await withCheckoutLock(c, dir, async () => {
            const busy = await withCheckoutLock(
                c,
                dir,
                () => Promise.resolve("unexpected"),
                0,
            ).catch((error) => error);
            assert(busy instanceof LockTimeout);
            throw failure;
        }).catch((error) => error);
        assert(result === failure);
        assert(await withCheckoutLock(c, dir, () => Promise.resolve(true), 0));
    } finally {
        await Deno.remove(dir, { recursive: true });
    }
});
async function commit(c: Context, cwd: string, file: string, text: string) {
    await Deno.writeTextFile(`${cwd}/${file}`, text);
    await git(c, cwd, "add", file);
    await git(c, cwd, "commit", "-qm", `${file}: ${text}`);
    return git(c, cwd, "rev-parse", "HEAD");
}
const find = (r: z.infer<typeof Result>, branch: string) => {
    const e = r.entries.find((e) => e.branch === branch);
    assert(e, `no entry for ${branch}`);
    return e;
};
async function exists(path: string) {
    try {
        await Deno.lstat(path);
        return true;
    } catch {
        return false;
    }
}

Deno.test("prune_merged removes merged checkouts and keeps the ones holding work", async () => {
    const dir = await Deno.realPath(await Deno.makeTempDir());
    const repo = `${dir}/repo`, trees = `${dir}/trees`;
    const { c, saved } = context(repo);
    await Deno.mkdir(repo);
    await git(c, repo, "init", "-q", "-b", "main");
    await git(c, repo, "config", "user.name", "Test");
    await git(c, repo, "config", "user.email", "test@example.invalid");
    await commit(c, repo, "base", "1");
    const branch = (name: string) => git(c, repo, "branch", name);
    const tree = (name: string) =>
        git(c, repo, "worktree", "add", "-q", `${trees}/${name}`, name);

    // Fast-forwarded into main, with a worktree and upstream config.
    await branch("ff-merged");
    await tree("ff-merged");
    await commit(c, `${trees}/ff-merged`, "ff", "1");
    await git(c, repo, "merge", "-q", "--ff-only", "ff-merged");
    await git(c, repo, "config", "branch.ff-merged.remote", "origin");
    // Rebased or cherry-picked: no ancestry, but every patch is in main.
    await branch("picked");
    await git(c, repo, "switch", "-q", "picked");
    const picked = await commit(c, repo, "picked", "1");
    await git(c, repo, "switch", "-q", "main");
    await commit(c, repo, "base", "2");
    await git(c, repo, "cherry-pick", picked);
    await branch("fresh");
    await branch("unique");
    await branch("dirty");
    await branch("staged");
    await branch("unique-tree");
    await branch("busy");
    await branch("locked");
    await branch("stale");
    await branch("unique-stale");
    for (
        const name of [
            "dirty",
            "staged",
            "unique-tree",
            "busy",
            "locked",
            "stale",
            "unique-stale",
        ]
    ) await tree(name);
    await git(c, repo, "switch", "-q", "unique");
    await commit(c, repo, "unique", "1");
    await git(c, repo, "switch", "-q", "main");
    await Deno.writeTextFile(`${trees}/dirty/base`, "edited");
    await Deno.writeTextFile(`${trees}/dirty/new`, "new");
    await Deno.writeTextFile(`${trees}/staged/added`, "x");
    await git(c, `${trees}/staged`, "add", "added");
    await commit(c, `${trees}/unique-tree`, "mine", "1");
    await git(c, repo, "worktree", "lock", `${trees}/locked`);
    await commit(c, `${trees}/unique-stale`, "lost", "1");
    await Deno.remove(`${trees}/stale`, { recursive: true });
    await Deno.remove(`${trees}/unique-stale`, { recursive: true });
    await git(
        c,
        repo,
        "worktree",
        "add",
        "-q",
        "--detach",
        `${trees}/detached`,
        "HEAD~1",
    );
    const sleeper = new Deno.Command("sleep", {
        args: ["60"],
        cwd: `${trees}/busy`,
    }).spawn();
    try {
        const plan = await pruneMerged({ dryRun: true }, c);
        equal(plan.inUseCheck, Deno.build.os === "linux" ? "proc" : "lsof");
        for (const b of ["ff-merged", "picked", "fresh", "stale"]) {
            equal(find(plan, b).action, "would-remove");
        }
        equal(
            plan.entries.find((e) => e.worktree === `${trees}/detached`)
                ?.action,
            "would-remove",
        );
        equal(plan.stale.sort(), [`${trees}/stale`, `${trees}/unique-stale`]);
        assert(await exists(`${trees}/ff-merged`));
        assert(render(plan).includes("Would remove 5"), render(plan));

        await extension.methods[0].prune_merged.execute({}, c);
        const result = Result.parse(saved.get("branch-cleanup"));
        for (const b of ["ff-merged", "picked", "fresh", "stale"]) {
            equal(find(result, b).action, "removed");
            equal(await git(c, repo, "branch", "--list", b), "");
        }
        assert(!await exists(`${trees}/ff-merged`));
        assert(!await exists(`${trees}/detached`));
        // Deleted branches drop their configuration, as `git branch -D` does.
        equal(
            await git(c, repo, "config", "--get-regexp", "^branch\\.")
                .catch(() => ""),
            "",
        );

        equal(find(result, "unique").reasons, ["unique-commits"]);
        equal(find(result, "unique").commits.map((x) => x.subject), [
            "unique: 1",
        ]);
        equal(find(result, "unique-stale").reasons, ["unique-commits"]);
        const dirty = find(result, "dirty");
        equal(dirty.reasons, ["uncommitted-changes"]);
        equal(dirty.changes, {
            staged: 0,
            unstaged: 1,
            untracked: 1,
            conflicted: 0,
            files: ["base", "new"],
        });
        equal(find(result, "staged").changes?.staged, 1);
        equal(find(result, "unique-tree").reasons, ["unique-commits"]);
        const busy = find(result, "busy");
        equal(busy.reasons, ["in-use"]);
        equal(busy.users.map((u) => u.pid), [sleeper.pid]);
        equal(find(result, "locked").reasons, ["locked"]);
        for (const b of ["dirty", "staged", "unique-tree", "busy", "locked"]) {
            assert(await exists(`${trees}/${b}`), b);
        }
        for (const b of ["unique", "unique-stale", "dirty", "busy"]) {
            assert(await git(c, repo, "branch", "--list", b), `${b} deleted`);
        }

        const markdown = render(result);
        assert(
            markdown.includes("Removed 5; 5 hold work; 2 skipped."),
            markdown,
        );
        assert(markdown.includes("unique: 1"), markdown);
        assert(markdown.includes("in-use: 1 process (sleep)"), markdown);
    } finally {
        sleeper.kill();
        await sleeper.status;
        await Deno.remove(dir, { recursive: true });
    }
});

Deno.test({
    name: "prune_merged leaves a worktree that gains a commit before removal",
    ignore: Deno.build.os !== "linux",
}, async () => {
    const dir = await Deno.realPath(await Deno.makeTempDir());
    const repo = `${dir}/repo`;
    const { c } = context(repo);
    await Deno.mkdir(repo);
    await git(c, repo, "init", "-q", "-b", "main");
    await git(c, repo, "config", "user.name", "Test");
    await git(c, repo, "config", "user.email", "test@example.invalid");
    await commit(c, repo, "base", "1");
    await git(
        c,
        repo,
        "worktree",
        "add",
        "-q",
        "-b",
        "racing",
        `${dir}/racing`,
    );
    const original = Deno.Command;
    // Commit in the worktree after inspection, during the in-use rescan.
    let scans = 0;
    Deno.Command = class extends original {
        constructor(command: string | URL, opts?: Deno.CommandOptions) {
            if (command === "find" && ++scans === 2) {
                new original("sh", {
                    args: [
                        "-c",
                        "echo x > late && git add late && git commit -qm late",
                    ],
                    cwd: `${dir}/racing`,
                }).outputSync();
            }
            super(command, opts);
        }
    };
    try {
        const result = await pruneMerged({}, c);
        const e = find(result, "racing");
        equal(e.action, "kept");
        equal(e.reasons, ["unique-commits"]);
        assert(await exists(`${dir}/racing`));
        equal(scans, 2);
    } finally {
        Deno.Command = original;
        await Deno.remove(dir, { recursive: true });
    }
});

Deno.test("prune_merged keeps worktrees when it cannot see running processes", async () => {
    const dir = await Deno.realPath(await Deno.makeTempDir());
    const repo = `${dir}/repo`;
    const { c } = context(repo);
    await Deno.mkdir(repo);
    await git(c, repo, "init", "-q", "-b", "main");
    await git(c, repo, "config", "user.name", "Test");
    await git(c, repo, "config", "user.email", "test@example.invalid");
    await commit(c, repo, "base", "1");
    await git(c, repo, "worktree", "add", "-q", "-b", "idle", `${dir}/idle`);
    await git(c, repo, "branch", "merged");
    const original = Deno.Command;
    Deno.Command = class extends original {
        constructor(command: string | URL, opts?: Deno.CommandOptions) {
            if (command === "find" || command === "lsof") {
                throw new Deno.errors.NotFound(String(command));
            }
            super(command, opts);
        }
    };
    try {
        const result = await pruneMerged({}, c);
        equal(result.inUseCheck, "unavailable");
        equal(find(result, "idle").reasons, ["in-use-unknown"]);
        assert(await exists(`${dir}/idle`));
        equal(find(result, "merged").action, "removed");
        assert(render(result).includes("every worktree was kept"));
    } finally {
        Deno.Command = original;
        await Deno.remove(dir, { recursive: true });
    }
});

async function fixture(c: Context, repo: string) {
    await Deno.mkdir(repo);
    await git(c, repo, "init", "-q", "-b", "main");
    await git(c, repo, "config", "user.name", "Test");
    await git(c, repo, "config", "user.email", "test@example.invalid");
    await commit(c, repo, "base", "1");
}

Deno.test("cleanup ignores inherited Git repository settings", async () => {
    const dir = await Deno.realPath(await Deno.makeTempDir());
    const repo = `${dir}/repo`, other = `${dir}/other`;
    const { c } = context(repo);
    const old = Deno.env.get("GIT_DIR");
    try {
        await fixture(c, repo);
        await fixture(c, other);
        await git(c, repo, "branch", "mine");
        await git(c, other, "branch", "theirs");
        Deno.env.set("GIT_DIR", `${other}/.git`);
        for (const dryRun of [true, false]) {
            const result = await pruneMerged({ dryRun }, c);
            equal(result.repo, repo);
            equal(
                find(result, "mine").action,
                dryRun ? "would-remove" : "removed",
            );
            assert(!result.entries.some((e) => e.branch === "theirs"));
        }
        assert(await git(c, other, "branch", "--list", "theirs"));
    } finally {
        if (old === undefined) Deno.env.delete("GIT_DIR");
        else Deno.env.set("GIT_DIR", old);
        await Deno.remove(dir, { recursive: true });
    }
});

Deno.test("cleanup honors lifecycle claims and rechecks them before deletion", async () => {
    const dir = await Deno.realPath(await Deno.makeTempDir());
    const repo = `${dir}/repo`, lifecycle = `${repo}/.git/yinz-lifecycle`;
    const { c } = context(repo);
    try {
        await fixture(c, repo);
        for (const branch of ["pending", "confirmed", "late", "missing"]) {
            await git(
                c,
                repo,
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                `${dir}/${branch}`,
            );
        }
        await Deno.remove(`${dir}/missing`, { recursive: true });
        await git(c, repo, "branch", "prepared");
        await git(c, repo, "branch", "reserved");
        await Deno.mkdir(lifecycle);
        const registry = `${lifecycle}/worktree-owners.json`;
        await Deno.writeTextFile(registry, '{"owners":[{}]}');
        const error = await pruneMerged({}, c).catch((e) => e);
        assert(error instanceof z.ZodError);
        const owners = [
            { issueKey: "1", worktree: `${dir}/pending`, pending: true },
            { issueKey: "2", worktree: `${dir}/confirmed` },
            { issueKey: "3", worktree: `${dir}/elsewhere`, branch: "prepared" },
            {
                issueKey: "4",
                worktree: `${dir}/gone`,
                branch: "reserved",
                cleanupId: "cleanup",
            },
            { issueKey: "5", worktree: `${dir}/missing` },
        ];
        await Deno.writeTextFile(registry, JSON.stringify({ owners }));
        c.globalArgs.repoPath = `${dir}/confirmed`;
        const plan = await pruneMerged({ dryRun: true }, c);
        equal(find(plan, "late").action, "would-remove");
        c.logger.info = (message) => {
            if (message !== "Inspecting branches") return;
            const lock = Deno.openSync(`${lifecycle}/worktree-ownership.lock`, {
                write: true,
            });
            try {
                assert(lock.tryLockSync(true));
                owners.push({ issueKey: "6", worktree: `${dir}/late` });
                Deno.writeTextFileSync(registry, JSON.stringify({ owners }));
            } finally {
                lock.close();
            }
        };
        const result = await pruneMerged({}, c);
        for (
            const branch of [
                "pending",
                "confirmed",
                "missing",
                "reserved",
                "prepared",
            ]
        ) {
            equal(find(plan, branch).reasons, ["lifecycle-owned"]);
            equal(find(result, branch).reasons, ["lifecycle-owned"]);
            assert(await git(c, repo, "branch", "--list", branch));
        }
        equal(find(result, "late").reasons, ["lifecycle-owned"]);
        assert(await exists(`${dir}/late`));
    } finally {
        await Deno.remove(dir, { recursive: true });
    }
});

Deno.test("worktree and branch removal hold the Python lifecycle flock", async () => {
    const dir = await Deno.realPath(await Deno.makeTempDir());
    const repo = `${dir}/repo`;
    const { c } = context(repo);
    const original = Deno.Command;
    try {
        await fixture(c, repo);
        await git(
            c,
            repo,
            "worktree",
            "add",
            "-q",
            "-b",
            "linked",
            `${dir}/linked`,
        );
        await git(c, repo, "branch", "standalone");
        const checked: string[] = [];
        Deno.Command = class extends original {
            constructor(command: string | URL, opts?: Deno.CommandOptions) {
                const args = opts?.args ?? [];
                if (
                    command === "git" && (args[0] === "update-ref" ||
                        (args[0] === "worktree" && args[1] === "remove"))
                ) {
                    const probe = new original("python3", {
                        args: [
                            "-c",
                            `import fcntl, sys
with open(sys.argv[1], "a+") as lock:
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        sys.exit(0)
    sys.exit(1)`,
                            `${repo}/.git/yinz-lifecycle/worktree-ownership.lock`,
                        ],
                    }).outputSync();
                    assert(
                        probe.success,
                        "lifecycle guard was free during removal",
                    );
                    checked.push(args[0]);
                }
                super(command, opts);
            }
        };
        const result = await pruneMerged({}, c);
        equal(find(result, "linked").action, "removed");
        equal(find(result, "standalone").action, "removed");
        equal(checked.sort(), ["update-ref", "update-ref", "worktree"]);
    } finally {
        Deno.Command = original;
        await Deno.remove(dir, { recursive: true });
    }
});

Deno.test("cleanup keeps the target branch checked out in a linked worktree", async () => {
    const dir = await Deno.realPath(await Deno.makeTempDir());
    const { c } = context(dir);
    try {
        for (const target of ["main", "trunk"]) {
            const repo = `${dir}/${target}-repo`, tree = `${dir}/${target}`;
            c.globalArgs.repoPath = repo;
            await fixture(c, repo);
            await git(c, repo, "switch", "-q", "-c", "work");
            if (target !== "main") await git(c, repo, "branch", target);
            await git(c, repo, "worktree", "add", "-q", tree, target);
            await git(
                c,
                repo,
                "worktree",
                "add",
                "-q",
                "-b",
                "merged",
                `${dir}/${target}-merged`,
            );
            // Held by no other branch, so deleting the target would lose it.
            const only = await commit(c, tree, "only", "1");
            for (const dryRun of [true, false]) {
                const result = await pruneMerged(
                    target === "main" ? { dryRun } : {
                        dryRun,
                        targetBranch: target,
                    },
                    c,
                );
                const e = find(result, target);
                equal(e.action, "kept");
                equal(e.reasons, ["target-branch"]);
                assert(render(result).includes("target-branch"));
                equal(
                    find(result, "merged").action,
                    dryRun ? "would-remove" : "removed",
                );
                assert(await exists(tree));
                equal(
                    await git(c, repo, "rev-parse", `refs/heads/${target}`),
                    only,
                );
            }
        }
    } finally {
        await Deno.remove(dir, { recursive: true });
    }
});

const refs = (c: Context, repo: string) =>
    git(c, repo, "for-each-ref", "--format=%(refname:lstrip=2)", "refs/heads/");
const alias = (c: Context, repo: string, name: string, to: string) =>
    git(c, repo, "symbolic-ref", `refs/heads/${name}`, `refs/heads/${to}`);

Deno.test("cleanup keeps the branch behind a symbolic target", async () => {
    const dir = await Deno.realPath(await Deno.makeTempDir());
    const { c } = context(dir);
    try {
        for (const linked of [true, false]) {
            const repo = `${dir}/repo-${linked}`,
                tree = `${dir}/tree-${linked}`;
            c.globalArgs.repoPath = repo;
            await fixture(c, repo);
            await alias(c, repo, "master", "main");
            const only = await commit(c, repo, "only", "1");
            await git(c, repo, "switch", "-q", "-c", "work", "HEAD~1");
            await git(c, repo, "branch", "merged");
            if (linked) {
                await git(c, repo, "worktree", "add", "-q", tree, "master");
            }
            for (const dryRun of [true, false]) {
                const result = await pruneMerged(
                    { targetBranch: "master", dryRun },
                    c,
                );
                equal(
                    result.entries.filter((e) => e.branch === "main")
                        .map((e) => [e.action, e.reasons]),
                    linked ? [["kept", ["target-branch"]]] : [],
                );
                equal(
                    find(result, "merged").action,
                    dryRun ? "would-remove" : "removed",
                );
            }
            equal(await refs(c, repo), "main\nmaster\nwork");
            equal(await git(c, repo, "rev-parse", "refs/heads/main"), only);
            equal(await exists(tree), linked);
        }
    } finally {
        await Deno.remove(dir, { recursive: true });
    }
});

Deno.test("cleanup keeps symbolic branches and the branches they point to", async () => {
    const dir = await Deno.realPath(await Deno.makeTempDir());
    const { c } = context(dir);
    try {
        // Git lists a checkout of an alias under the branch it points to.
        for (const checkout of ["none", "linked", "primary"]) {
            const repo = `${dir}/${checkout}`, tree = `${dir}/${checkout}-tree`;
            c.globalArgs.repoPath = repo;
            await fixture(c, repo);
            await git(c, repo, "branch", "feature");
            await git(c, repo, "branch", "merged");
            await alias(c, repo, "alias", "main");
            await alias(c, repo, "nested", "alias");
            await alias(c, repo, "other", "feature");
            if (checkout === "primary") {
                await git(c, repo, "symbolic-ref", "HEAD", "refs/heads/alias");
            }
            if (checkout === "linked") {
                await git(c, repo, "switch", "-q", "-c", "work");
                await git(c, repo, "worktree", "add", "-q", tree, "alias");
                await git(
                    c,
                    repo,
                    "worktree",
                    "add",
                    "-q",
                    tree + "2",
                    "other",
                );
            }
            const result = await pruneMerged({}, c);
            for (const name of ["alias", "nested", "other", "feature"]) {
                equal(find(result, name).action, "kept");
                equal(find(result, name).reasons, ["symbolic-ref"]);
            }
            equal(find(result, "merged").action, "removed");
            assert(render(result).includes("symbolic-ref"));
            equal(
                (await refs(c, repo)).split("\n").filter((b) => b !== "work"),
                ["alias", "feature", "main", "nested", "other"],
            );
            // No checkout is left on a missing branch.
            for (
                const path of checkout === "linked"
                    ? [repo, tree, tree + "2"]
                    : [repo]
            ) {
                equal(await git(c, path, "status", "--porcelain"), "");
                await git(c, path, "rev-parse", "--verify", "HEAD");
            }
        }
    } finally {
        await Deno.remove(dir, { recursive: true });
    }
});
