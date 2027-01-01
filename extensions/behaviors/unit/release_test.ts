import { join } from "node:path";
import {
  behavior,
  checkArchives,
  checksums,
  type Context,
  nextVersion,
  parseRefs,
  releaseMergeLock,
  setVersion,
  tagCommit,
  TARGETS,
  workspacePackage,
} from "../release.ts";

const COMMIT = "a".repeat(40);
const OTHER = "b".repeat(40);

function equal(actual: unknown, expected: unknown) {
  const [a, e] = [actual, expected].map((v) => JSON.stringify(v, null, 1));
  if (a !== e) throw new Error(`${a}\n!=\n${e}`);
}
async function rejects(action: () => unknown, message: string) {
  try {
    await action();
  } catch (error) {
    if (error instanceof Error && error.message.includes(message)) return;
    throw error;
  }
  throw new Error(`Expected a failure mentioning: ${message}`);
}

// Stands in for gh, with GitHub's state in one JSON file. Git is real.
const FAKE_GH = `#!/usr/bin/env python3
import hashlib, json, os, pathlib, sys
state_path = pathlib.Path(os.environ["RELEASE_TEST_STATE"])
state = json.loads(state_path.read_text())
args = sys.argv[1:]
command = " ".join(args[:2])
assert args[args.index("--repo") + 1] == "zacharyhamm/yinz", args
release = state["release"]
if command == "run list":
    print(json.dumps(state["runs"]))
elif command == "release view":
    if release is None:
        sys.exit("release not found")
    print(json.dumps(release))
else:
    state["calls"].append(args[1])
    if command == "run cancel":
        for run in state["runs"]:
            if str(run["databaseId"]) == args[2]:
                run["status"] = "completed"
    elif command == "release create":
        assert "--draft" in args and "--verify-tag" in args, args
        state["release"] = {"isDraft": True, "isPrerelease": "--prerelease" in args,
                            "url": "https://example.test/release", "assets": []}
    elif command == "release upload":
        for path in args[3:args.index("--clobber")]:
            digest = hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()
            if state["corrupt"]:
                digest = "0" * 64
            release["assets"].append({"name": pathlib.Path(path).name, "digest": "sha256:" + digest})
        # The tag push's own run can register after publishing begins.
        state["runs"] += state["lateRuns"]
    elif command == "release edit":
        assert "--draft=false" in args, args
        release["isDraft"] = False
    else:
        sys.exit("unexpected command: " + command)
    state_path.write_text(json.dumps(state))
`;

type State = {
  runs: { databaseId: number; status: string }[];
  lateRuns: { databaseId: number; status: string }[];
  release: null | {
    isDraft: boolean;
    isPrerelease: boolean;
    url: string;
    assets: { name: string; digest: string }[];
  };
  corrupt: boolean;
  calls: string[];
};

const MANIFEST = `[package]
version.workspace = true
[workspace.package]
version = "0.1.7"
rust-version = "1.100.1"
[workspace.dependencies]
yinz-core = { path = "yinz-core", version = "0.1.7" }
other = { version = "0.1.7" }
`;
const LOCK = `version = 4

[[package]]
name = "other"
version = "0.1.7"
source = "registry+https://example.test"

[[package]]
name = "yinz-core"
version = "0.1.7"
`;

/** A checkout at 0.1.7 with its origin, a fake GitHub and the release methods. */
class Fixture {
  readonly outputs: Record<string, Record<string, unknown>> = {};
  readonly warnings: string[] = [];
  readonly controller = new AbortController();
  /** Settles once a step reports that it is waiting for a merge. */
  readonly waiting = Promise.withResolvers<void>();
  readonly #saved = new Map<string, string | undefined>();
  private constructor(readonly root: string) {}

  static async create(state: Partial<State> = {}) {
    const f = new Fixture(await Deno.makeTempDir());
    const bin = join(f.root, "bin");
    await Deno.mkdir(bin);
    await Deno.writeTextFile(join(bin, "gh"), FAKE_GH, { mode: 0o755 });
    const env = {
      PATH: `${bin}:${Deno.env.get("PATH")}`,
      RELEASE_TEST_STATE: join(f.root, "state.json"),
      XDG_CACHE_HOME: join(f.root, "cache"),
      GIT_CONFIG_GLOBAL: "/dev/null",
      GIT_CONFIG_NOSYSTEM: "1",
      GIT_AUTHOR_NAME: "Test",
      GIT_AUTHOR_EMAIL: "test@example.test",
      GIT_COMMITTER_NAME: "Test",
      GIT_COMMITTER_EMAIL: "test@example.test",
    };
    for (const [name, value] of Object.entries(env)) {
      f.#saved.set(name, Deno.env.get(name));
      Deno.env.set(name, value);
    }
    await f.setState({
      runs: [],
      lateRuns: [],
      release: null,
      corrupt: false,
      calls: [],
      ...state,
    });
    await f.git("init", "--quiet", "--bare", f.origin);
    await f.git("init", "--quiet", "--initial-branch=main", f.repo);
    await Deno.writeTextFile(join(f.repo, "Cargo.toml"), MANIFEST);
    await Deno.writeTextFile(join(f.repo, "Cargo.lock"), LOCK);
    await Deno.writeTextFile(join(f.repo, "notes"), "notes\n");
    await f.commit("Prepare v0.1.7");
    await f.git("-C", f.repo, "tag", "-a", "v0.1.7", "-m", "Yinz v0.1.7");
    await f.git("-C", f.repo, "remote", "add", "origin", f.origin);
    await f.git("-C", f.repo, "push", "--quiet", "origin", "main", "v0.1.7");
    return f;
  }

  async [Symbol.asyncDispose]() {
    releaseMergeLock();
    for (const [name, value] of this.#saved) {
      if (value === undefined) Deno.env.delete(name);
      else Deno.env.set(name, value);
    }
    await Deno.remove(this.root, { recursive: true });
  }

  get repo() {
    return join(this.root, "repo");
  }
  get origin() {
    return join(this.root, "origin.git");
  }

  async git(...args: string[]) {
    const r = await new Deno.Command("git", { args }).output();
    const decode = (bytes: Uint8Array) => new TextDecoder().decode(bytes);
    if (!r.success) throw new Error(decode(r.stderr));
    return decode(r.stdout).trimEnd();
  }
  async commit(message: string) {
    await this.git("-C", this.repo, "add", "--all");
    await this.git("-C", this.repo, "commit", "--quiet", "-m", message);
  }
  async commitVersion(version: string) {
    const manifest = MANIFEST.replaceAll("0.1.7", version);
    await Deno.writeTextFile(join(this.repo, "Cargo.toml"), manifest);
    await this.commit(`Start ${version}`);
  }
  resolve(repo: string, revision: string) {
    return this.git("-C", repo, "rev-parse", "--verify", revision);
  }
  /** Take the lock as a lifecycle merge does, or return null if it is held. */
  async merge() {
    const locks = join(this.repo, ".git/yinz-lifecycle");
    await Deno.mkdir(locks, { recursive: true });
    const lock = await Deno.open(join(locks, "merge.lock"), {
      create: true,
      write: true,
    });
    if (await lock.tryLock(true)) return lock;
    lock.close();
    return null;
  }
  async mergeIsBlocked() {
    using lock = await this.merge();
    return lock === null;
  }
  async moveMain(notes: string) {
    await Deno.writeTextFile(join(this.repo, "notes"), notes);
    await this.commit(notes);
    return await this.resolve(this.repo, "main");
  }
  /** Every ref on origin and in the checkout, to show that nothing moved. */
  async refs() {
    return await this.git("-C", this.repo, "for-each-ref") +
      await this.git("-C", this.origin, "for-each-ref");
  }

  async state(): Promise<State> {
    return JSON.parse(
      await Deno.readTextFile(join(this.root, "state.json")),
    );
  }
  setState(state: State) {
    return Deno.writeTextFile(
      join(this.root, "state.json"),
      JSON.stringify(state),
    );
  }

  get context(): Context {
    return {
      repoDir: this.repo,
      signal: this.controller.signal,
      logger: {
        info: (message) => {
          if (message.startsWith("Waiting")) this.waiting.resolve();
        },
        warning: (message) => void this.warnings.push(message),
      },
      writeResource: (_spec, name, value) => {
        this.outputs[name] = value;
        return Promise.resolve({ name });
      },
      createFileWriter: () => {
        throw new Error("Only builds write logs");
      },
    };
  }

  pin(channel: "alpha" | "stable", publish = true) {
    return behavior.methods.pin.execute({ channel, publish }, this.context);
  }
  /** Stand in for the builds, then check the archives together. */
  async assemble() {
    const source = this.outputs.source;
    const archives = await Promise.all(TARGETS.map(async (target) => {
      const name = `yinz-${target}.tar.gz`;
      const bytes = new TextEncoder().encode(target);
      await Deno.writeFile(join(this.dist, name), bytes);
      const digest = await crypto.subtle.digest("SHA-256", bytes);
      return {
        name,
        target,
        commit: source.commit,
        rust: source.rust,
        builtOn: "test",
        size: bytes.length,
        sha256: new Uint8Array(digest).toHex(),
      };
    }));
    const { assemble } = behavior.methods;
    await assemble.execute(
      assemble.arguments.parse({ source: this.outputs.source, archives }),
      this.context,
    );
  }
  get dist() {
    return join(this.outputs.source.workDir as string, "dist");
  }
  tag() {
    const { tag } = behavior.methods;
    return tag.execute(
      tag.arguments.parse({ source: this.outputs.source }),
      this.context,
    );
  }
  publish() {
    const { publish } = behavior.methods;
    return publish.execute(
      publish.arguments.parse({ bundle: this.outputs.bundle }),
      this.context,
    );
  }
}

const draft = {
  isDraft: true,
  isPrerelease: false,
  url: "https://example.test/release",
  assets: [],
};

Deno.test("a tag resolves to its commit rather than its tag object", () => {
  const annotated = parseRefs(
    `${OTHER}\trefs/tags/v1.2.3\n${COMMIT}\trefs/tags/v1.2.3^{}\n`,
  );
  equal(tagCommit(annotated, "v1.2.3"), COMMIT);
  equal(tagCommit(parseRefs(`${OTHER}\trefs/tags/v1.2.3\n`), "v1.2.3"), OTHER);
  equal(tagCommit(parseRefs(""), "v1.2.3"), undefined);
});

Deno.test("the next version follows the channel", async () => {
  for (
    const [current, tagged, alpha, stable] of [
      ["0.1.7", true, "0.1.8-alpha.0", "0.1.8"],
      ["0.1.8-alpha.9", true, "0.1.8-alpha.10", "0.1.8"],
      // Set by hand and not released yet.
      ["0.2.0", false, "0.2.0-alpha.0", "0.2.0"],
      ["0.2.0-alpha.0", false, "0.2.0-alpha.0", "0.2.0"],
    ] as const
  ) {
    equal(nextVersion(current, "alpha", tagged), alpha);
    equal(nextVersion(current, "stable", tagged), stable);
  }
  await rejects(
    () => nextVersion("0.1.0-beta.1", "alpha", true),
    "Can't infer",
  );
});

Deno.test("a version bump changes only the workspace's packages", () => {
  const manifest = setVersion("Cargo.toml", MANIFEST, "0.1.7", "0.1.8");
  equal(workspacePackage(manifest).version, "0.1.8");
  equal(manifest.match(/0\.1\.8/g)!.length, 2);
  equal(manifest.includes('other = { version = "0.1.7" }'), true);
  const lock = setVersion("a/Cargo.lock", LOCK, "0.1.7", "0.1.8");
  equal(lock, LOCK.replace(/0\.1\.7"\n$/, '0.1.8"\n'));
});

Deno.test("the release version comes from the workspace package", async () => {
  const manifest = `[package]
version.workspace = true
[workspace.dependencies]
version = "9.9.9"
[workspace.package]
version = "1.2.3"
# Comment
rust-version = "1.100.1"
[profile.release]
`;
  equal(workspacePackage(manifest), { version: "1.2.3", rust: "1.100.1" });
  await rejects(() => workspacePackage("[package]\n"), "no workspace version");
});

Deno.test("checksums keep the published line format and order", () => {
  const file = (name: string, digit: string) => ({
    name,
    sha256: digit.repeat(64),
    size: 1,
  });
  equal(
    checksums([file("yinz-x.tar.gz", "1"), file("yinz-a.tar.gz", "2")]),
    `${"2".repeat(64)}  ./yinz-a.tar.gz\n${"1".repeat(64)}  ./yinz-x.tar.gz\n`,
  );
});

Deno.test("archives must cover every target from one commit and compiler", async () => {
  const source = { commit: COMMIT, rust: "1.2.3" };
  const archives = TARGETS.map((target) => ({
    ...source,
    target,
    name: target,
    builtOn: "test",
    sha256: "0".repeat(64),
    size: 1,
  }));
  checkArchives(source, archives);
  await rejects(
    () => checkArchives(source, archives.slice(1)),
    "Expected one x86_64-unknown-linux-gnu archive: 0",
  );
  for (const change of [{ commit: OTHER }, { rust: "1.2.4" }]) {
    const mixed = [{ ...archives[0], ...change }, ...archives.slice(1)];
    await rejects(() => checkArchives(source, mixed), "was built from");
  }
});

Deno.test("tags and hosts can't carry shell syntax or options", () => {
  const source = {
    tag: "v1.2.3",
    commit: COMMIT,
    base: COMMIT,
    rust: "1.2.3",
    prerelease: false,
    workDir: "/work",
  };
  const target = "aarch64-apple-darwin";
  const valid = (change: Record<string, unknown>, tag = "v1.2.3") =>
    behavior.methods.build.arguments.safeParse({
      target,
      source: { ...source, tag },
      ...change,
    }).success;
  for (const host of ["cube", "me@cube.local"]) equal(valid({ host }), true);
  for (const host of ["-oProxyCommand=id", "cube id", "cube;id"]) {
    equal(valid({ host }), false);
  }
  equal(valid({}), false);
  equal(valid({ host: "cube", image: "image" }), false);
  equal(valid({ host: "cube" }, "v1.2.3-alpha.4"), true);
  for (const tag of ["1.2.3", "v1.2", "v1.2.3;id", "v1.2.3-$(id)", "--help"]) {
    equal(valid({ host: "cube" }, tag), false);
  }
});

Deno.test("preparing a release moves no branch, tag or file", async () => {
  await using f = await Fixture.create();
  const before = await f.refs();
  await f.pin("alpha");
  const { tag, commit, base, prerelease } = f.outputs.source;
  equal([tag, prerelease], ["v0.1.8-alpha.0", true]);
  equal(await f.refs(), before);
  equal(await f.git("-C", f.repo, "status", "--porcelain"), "");
  equal(await f.resolve(f.repo, `${commit}^`), base);
  equal(
    await f.git("-C", f.repo, "log", "-1", "--format=%B", `${commit}`),
    "Prepare v0.1.8-alpha.0",
  );
  equal(
    await f.git("-C", f.repo, "diff", "--name-only", `${base}`, `${commit}`),
    "Cargo.lock\nCargo.toml",
  );
  const { stdout } = await new Deno.Command("tar", {
    args: ["-xOf", join(f.dist, "../source.tar"), "Cargo.toml"],
  }).output();
  const manifest = new TextDecoder().decode(stdout);
  equal(workspacePackage(manifest).version, "0.1.8-alpha.0");
});

Deno.test("a version set by hand is released without another commit", async () => {
  await using f = await Fixture.create();
  await f.commitVersion("0.2.0");
  await f.git("-C", f.repo, "push", "--quiet", "origin", "main");
  await f.pin("stable");
  equal(f.outputs.source.tag, "v0.2.0");
  equal(f.outputs.source.commit, f.outputs.source.base);
});

Deno.test("unpushed commits reach origin only with the tag", async () => {
  await using f = await Fixture.create();
  const unpushed = await f.moveMain("unpushed");
  const before = await f.refs();
  await f.pin("stable");
  equal(f.outputs.source.base, unpushed);
  equal(await f.refs(), before);
  await f.tag();
  equal(await f.resolve(f.origin, "main^"), unpushed);
  equal(await f.resolve(f.origin, "main"), f.outputs.source.commit);
});

Deno.test("only a dry run ignores commits that local main lacks", async () => {
  await using f = await Fixture.create();
  const other = await f.git(
    ...["-C", f.origin, "commit-tree", "main^{tree}", "-p", "main"],
    ...["-m", "Never fetched"],
  );
  await f.git("-C", f.origin, "update-ref", "refs/heads/main", other);
  await rejects(() => f.pin("stable"), "commits that local main lacks");
  equal(await f.mergeIsBlocked(), false);
  await f.pin("stable", false);
  equal(f.outputs.source.tag, "v0.1.8");
  equal(await f.mergeIsBlocked(), false);
});

Deno.test("a release waits for a running merge and includes it", async () => {
  await using f = await Fixture.create();
  let merged: string;
  let pinned: Promise<unknown>;
  {
    using _lock = await f.merge();
    pinned = f.pin("stable");
    await f.waiting.promise;
    merged = await f.moveMain("merged");
  }
  await pinned;
  equal(f.outputs.source.base, merged);
});

Deno.test("cancelling a release stops its wait for a merge", async () => {
  await using f = await Fixture.create();
  using _lock = await f.merge();
  const pinned = f.pin("stable");
  await f.waiting.promise;
  f.controller.abort();
  await rejects(() => pinned, "aborted");
});

Deno.test("merges wait until the tag is pushed", async () => {
  await using f = await Fixture.create();
  await f.pin("stable");
  equal(await f.mergeIsBlocked(), true);
  await f.assemble();
  equal(await f.mergeIsBlocked(), true);
  await f.tag();
  equal(await f.mergeIsBlocked(), false);
});

Deno.test("an inferred version that already has a tag is refused", async () => {
  await using f = await Fixture.create();
  await f.git("-C", f.repo, "tag", "v0.1.8");
  await rejects(() => f.pin("stable"), "exists locally");
  await f.git("-C", f.repo, "push", "--quiet", "origin", "v0.1.8");
  await rejects(() => f.pin("stable"), "already on origin");
});

Deno.test("tagging pushes the commit with an annotated tag and updates main", async () => {
  await using f = await Fixture.create();
  await f.pin("stable");
  await f.tag();
  const { commit } = f.outputs.source;
  // A retry after a lost acknowledgement changes nothing.
  const after = await f.refs();
  await f.tag();
  equal(await f.refs(), after);
  for (const repo of [f.origin, f.repo]) {
    equal(await f.resolve(repo, "refs/heads/main"), commit);
    equal(await f.resolve(repo, "refs/tags/v0.1.8^{commit}"), commit);
    equal(
      await f.git("-C", repo, "cat-file", "-t", "refs/tags/v0.1.8"),
      "tag",
    );
  }
  equal(await f.git("-C", f.repo, "status", "--porcelain"), "");
  equal(f.warnings, []);
  // The next release continues from the one just tagged.
  await f.pin("alpha");
  equal(f.outputs.source.tag, "v0.1.9-alpha.0");
});

Deno.test("a resumed run pushes nothing if main moved", async () => {
  await using f = await Fixture.create();
  await f.pin("stable");
  const { base } = f.outputs.source;
  // The failed run's exit released the lock, so a merge could start.
  releaseMergeLock();
  let tagged: Promise<unknown>;
  {
    using _lock = await f.merge();
    tagged = f.tag();
    // Handle an early failure here instead of as an unhandled rejection.
    tagged.catch(() => {});
    await f.waiting.promise;
    await f.moveMain("merged");
  }
  const moved = await f.refs();
  await rejects(() => tagged, "Local main moved");
  equal(await f.refs(), moved);
  equal(await f.mergeIsBlocked(), false);
  await f.git("-C", f.repo, "push", "--quiet", "origin", "main");
  await f.git("-C", f.repo, "reset", "--quiet", "--hard", `${base}`);
  const pushed = await f.refs();
  await rejects(() => f.tag(), "commits that local main lacks");
  equal(await f.refs(), pushed);
});

Deno.test("edited manifests delay local main but not the release", async () => {
  await using f = await Fixture.create();
  await f.pin("stable");
  const edited = MANIFEST + "# Work in progress\n";
  await Deno.writeTextFile(join(f.repo, "Cargo.toml"), edited);
  await f.tag();
  equal(await f.resolve(f.origin, "main"), f.outputs.source.commit);
  equal(await f.resolve(f.repo, "main"), f.outputs.source.base);
  equal(await Deno.readTextFile(join(f.repo, "Cargo.toml")), edited);
  equal(f.warnings.length, 1);
});

/** Run every step up to publishing. */
async function tagged(
  channel: "alpha" | "stable" = "stable",
  state: Partial<State> = {},
) {
  const f = await Fixture.create(state);
  await f.pin(channel);
  await f.assemble();
  await f.tag();
  return f;
}

Deno.test("the checksum file satisfies sha256sum", async () => {
  await using f = await Fixture.create();
  await f.pin("stable");
  await f.assemble();
  const { success } = await new Deno.Command("sha256sum", {
    args: ["--check", "--strict", "SHA256SUMS"],
    cwd: f.dist,
  }).output();
  equal(success, true);
});

Deno.test("publishing uploads to a draft before making it public", async () => {
  await using f = await tagged();
  await f.publish();
  const { calls, release } = await f.state();
  equal(calls, ["create", "upload", "edit"]);
  equal([release!.isDraft, release!.isPrerelease], [false, false]);
  equal(release!.assets.length, 4);
  equal(f.outputs.release.url, "https://example.test/release");
});

Deno.test("an alpha publishes a prerelease", async () => {
  await using f = await tagged("alpha");
  await f.publish();
  equal(f.outputs.release.tag, "v0.1.8-alpha.0");
  equal(f.outputs.release.prerelease, true);
});

Deno.test("publishing finishes an existing draft", async () => {
  await using f = await tagged("stable", { release: draft });
  await f.publish();
  equal((await f.state()).calls, ["upload", "edit"]);
});

Deno.test("publishing cancels the Actions runs its tag started", async () => {
  await using f = await tagged("stable", {
    runs: [{ databaseId: 7, status: "queued" }],
    lateRuns: [{ databaseId: 8, status: "in_progress" }],
  });
  await f.publish();
  const { calls, runs } = await f.state();
  equal(calls, ["cancel", "create", "upload", "edit", "cancel"]);
  equal(runs.map((r) => r.status), ["completed", "completed"]);
});

Deno.test("publishing refuses changed files, tags and releases", async () => {
  {
    await using f = await tagged();
    await f.setState({
      ...await f.state(),
      release: { ...draft, isDraft: false },
    });
    await rejects(() => f.publish(), "already published");
    equal((await f.state()).calls, []);
  }
  await using f = await tagged();
  const main = await f.resolve(f.origin, "main^");
  await f.git("-C", f.origin, "tag", "--force", "v0.1.8", main);
  await rejects(() => f.publish(), "on origin names");
  await Deno.writeTextFile(join(f.dist, `yinz-${TARGETS[0]}.tar.gz`), "new");
  await rejects(() => f.publish(), "changed after it was built");
  equal((await f.state()).calls, []);
});

Deno.test("a draft with wrong or leftover assets stays private", async () => {
  const stale = { name: "stale.tar.gz", digest: `sha256:${"0".repeat(64)}` };
  for (
    const state of [
      { corrupt: true },
      { release: { ...draft, assets: [stale] } },
    ]
  ) {
    await using f = await tagged("stable", state);
    await rejects(() => f.publish(), "assets don't match");
    const { calls, release } = await f.state();
    equal(release!.isDraft, true);
    equal(calls.includes("edit"), false);
  }
});

/** A merge's place in the queue, held by the lifecycle's own Python code. */
class QueuedMerge implements AsyncDisposable {
  static #script = `
import json, pathlib, sys
sys.path.insert(0, sys.argv[1])
import merge_queue
directory = pathlib.Path(sys.argv[2])
directory.mkdir(exist_ok=True)
place = merge_queue.join(directory, {"label": sys.argv[3]})
print("joined", flush=True)
for line in sys.stdin:
    print(json.dumps(place.ahead()), flush=True)
place.leave()
`;
  readonly #child: Deno.ChildProcess;
  readonly #lines: ReadableStreamDefaultReader<string>;
  readonly #input: WritableStreamDefaultWriter<Uint8Array>;

  private constructor(f: Fixture, label: string) {
    const scripts = new URL(
      "../../../scripts/issue_lifecycle",
      import.meta.url,
    );
    this.#child = new Deno.Command("python3", {
      args: [
        ...["-B", "-c", QueuedMerge.#script, scripts.pathname],
        ...[join(f.repo, ".git/yinz-lifecycle"), label],
      ],
      stdin: "piped",
      stdout: "piped",
    }).spawn();
    this.#lines = this.#child.stdout.pipeThrough(new TextDecoderStream())
      .getReader();
    this.#input = this.#child.stdin.getWriter();
  }
  static async join(f: Fixture, label: string) {
    const merge = new QueuedMerge(f, label);
    equal((await merge.#lines.read()).value, "joined\n");
    return merge;
  }
  async ahead() {
    await this.#input.write(new TextEncoder().encode("\n"));
    return JSON.parse((await this.#lines.read()).value!);
  }
  async [Symbol.asyncDispose]() {
    await this.#input.close();
    await this.#lines.cancel();
    await this.#child.status;
  }
}

Deno.test("a release takes its turn in the merge queue until it is tagged", async () => {
  await using f = await Fixture.create();
  const first = await QueuedMerge.join(f, "first");
  const pinned = f.pin("stable");
  pinned.catch(() => {});
  await f.waiting.promise;
  // Waiting for its turn, a release leaves the merge ahead free to land.
  equal(await f.mergeIsBlocked(), false);
  await using behind = await QueuedMerge.join(f, "behind");
  const release = ["a release", null, null];
  equal(await behind.ahead(), [["first", null, null], release]);
  await first[Symbol.asyncDispose]();
  await pinned;
  equal(await f.mergeIsBlocked(), true);
  equal(await behind.ahead(), [release]);
  await f.tag();
  equal(await behind.ahead(), []);
});
