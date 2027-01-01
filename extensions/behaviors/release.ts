/** Version, build, tag and publish a Yinz release without GitHub's runners. @module */
import { basename, dirname, join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { z } from "npm:zod@4.6.7";

const REPO = "zacharyhamm/yinz";
/** Two Linux builds run at once; leave the workstation's other threads free. */
const LINUX_JOBS = 16;
export const TARGETS = [
  "x86_64-unknown-linux-gnu",
  "aarch64-unknown-linux-gnu",
  "aarch64-apple-darwin",
] as const;

// These reach remote shells, so the patterns admit no quoting or options.
const Tag = z.string().regex(
  /^v\d+\.\d+\.\d+(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$/,
);
const Commit = z.string().regex(/^[0-9a-f]{40}$/);
const Rust = z.string().regex(/^\d+\.\d+\.\d+$/);
const Host = z.string().regex(/^[A-Za-z0-9_][A-Za-z0-9._@-]*$/);
const Sha256 = z.string().regex(/^[0-9a-f]{64}$/);

const Source = z.object({
  tag: Tag,
  commit: Commit,
  base: Commit.describe("main's commit before any version bump"),
  rust: Rust,
  prerelease: z.boolean(),
  workDir: z.string(),
});
const Builder = z.object({ image: z.string(), rust: Rust });
const File = z.object({
  name: z.string(),
  sha256: Sha256,
  size: z.number().int().positive(),
});
const Archive = File.extend({
  target: z.enum(TARGETS),
  commit: Commit,
  rust: Rust,
  builtOn: z.string(),
});
const Bundle = z.object({
  tag: Tag,
  commit: Commit,
  directory: z.string(),
  files: z.array(File),
});
const Tagged = z.object({ tag: Tag, commit: Commit });
const Release = z.object({
  tag: Tag,
  commit: Commit,
  url: z.url(),
  prerelease: z.boolean(),
  files: z.array(File),
});
type File = z.infer<typeof File>;
type Archive = z.infer<typeof Archive>;

const Channel = z.enum(["alpha", "stable"]);
const PinArgs = z.object({
  channel: Channel,
  publish: z.boolean().describe(
    "Wait for local merges and hold new ones until the tag is pushed",
  ),
}).strict();
const ImageArgs = z.object({ rust: Rust }).strict();
const BuildArgs = z.object({
  target: z.enum(TARGETS),
  source: Source,
  image: z.string().optional().describe("Local container image, for Linux"),
  host: Host.optional().describe("SSH host, for macOS"),
}).strict().refine((a) => (a.image === undefined) !== (a.host === undefined), {
  message: "Give either image or host",
});
const AssembleArgs = z.object({ source: Source, archives: z.array(Archive) })
  .strict();
const TagArgs = z.object({ source: Source }).strict();
const PublishArgs = z.object({ bundle: Bundle }).strict();

type Handle = { name: string };
export interface Context {
  repoDir: string;
  signal: AbortSignal;
  logger: {
    info: (message: string, values: Record<string, unknown>) => void;
    warning: (message: string, values: Record<string, unknown>) => void;
  };
  writeResource: (
    spec: string,
    name: string,
    value: Record<string, unknown>,
  ) => Promise<Handle>;
  createFileWriter: (spec: string, name: string) => {
    writeStream: (stream: ReadableStream<Uint8Array>) => Promise<Handle>;
  };
}

/** Run a command. With `log`, store its combined output as that file. */
async function run(c: Context, argv: string[], options: {
  cwd?: string;
  env?: Record<string, string>;
  input?: string | ReadableStream<Uint8Array>;
  log?: string;
} = {}) {
  c.signal.throwIfAborted();
  const { cwd, env, input, log } = options;
  const [program, ...args] = log
    ? ["bash", "-c", 'exec "$@" 2>&1', "bash", ...argv]
    : argv;
  const child = new Deno.Command(program, {
    args,
    cwd,
    env,
    stdin: input === undefined ? "null" : "piped",
    stdout: "piped",
    stderr: "piped",
    signal: c.signal,
  }).spawn();
  const [text, stored] = log ? child.stdout.tee() : [child.stdout, null];
  const [status, stdout, stderr, handle] = await Promise.all([
    child.status,
    new Response(text).text(),
    new Response(child.stderr).text(),
    stored ? c.createFileWriter("log", log!).writeStream(stored) : null,
    // A command that exits before reading everything reports through its status.
    input === undefined
      ? null
      : new Response(input).body!.pipeTo(child.stdin).catch(() => {}),
  ]);
  c.signal.throwIfAborted();
  if (!status.success) {
    const output = (log ? stdout : stderr).trimEnd().split("\n").slice(-30);
    throw new Error(
      `${argv.slice(0, 3).join(" ")} failed (${status.code}):\n${
        output.join("\n")
      }`,
    );
  }
  return { stdout, handles: handle ? [handle] : [] };
}

async function describe(path: string): Promise<File> {
  const bytes = await Deno.readFile(path);
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  return {
    name: basename(path),
    sha256: new Uint8Array(digest).toHex(),
    size: bytes.length,
  };
}

type Refs = Map<string, string>;
/** Refs by name, from `git ls-remote` output. */
export function parseRefs(output: string): Refs {
  return new Map(
    output.split("\n").filter(Boolean).map((line) => {
      const [object, ref] = line.split("\t");
      return [ref, object];
    }),
  );
}

/** The commit a tag names. An annotated tag's own ref is the tag object. */
export function tagCommit(refs: Refs, tag: string) {
  return refs.get(`refs/tags/${tag}^{}`) ?? refs.get(`refs/tags/${tag}`);
}

/**
 * The version to release after `current`, the one in main's manifest. A version
 * that isn't `tagged` yet was set by hand, for example to start 0.2.0.
 */
export function nextVersion(
  current: string,
  channel: z.infer<typeof Channel>,
  tagged: boolean,
): string {
  const parts = current.match(/^(\d+\.\d+)\.(\d+)(?:-alpha\.(\d+))?$/);
  if (!parts) throw new Error(`Can't infer the version after ${current}`);
  const [, minor, patch, alpha] = parts;
  const released = tagged && alpha === undefined;
  const target = `${minor}.${Number(patch) + (released ? 1 : 0)}`;
  if (channel === "stable") return target;
  const number = alpha === undefined ? 0 : Number(alpha) + (tagged ? 1 : 0);
  return `${target}-alpha.${number}`;
}

/** Move the workspace's own packages to another version, as `path` records it. */
export function setVersion(
  path: string,
  text: string,
  from: string,
  to: string,
): string {
  const [old, now] = [`version = "${from}"`, `version = "${to}"`];
  if (basename(path) === "Cargo.lock") {
    // Only workspace packages have no source. Leave a dependency's equal version.
    return text.split(/^(?=\[\[package\]\]$)/m).map((entry) =>
      entry.includes("\nsource = ") ? entry : entry.replace(old, now)
    ).join("");
  }
  return text.split(/^(?=\[)/m).map((section) =>
    section.startsWith("[workspace.package]")
      ? section.replace(old, now)
      : section.split("\n").map((line) =>
        line.includes("path = ") ? line.replace(old, now) : line
      ).join("\n")
  ).join("");
}

/** The release version and compiler recorded in the workspace manifest. */
export function workspacePackage(manifest: string) {
  const section = manifest.split(/^\[/m).find((s) =>
    s.startsWith("workspace.package]")
  );
  const field = (name: string) => {
    const value = section?.match(new RegExp(`^${name} = "([^"]+)"`, "m"))?.[1];
    if (!value) throw new Error(`Cargo.toml has no workspace ${name}`);
    return value;
  };
  return { version: field("version"), rust: Rust.parse(field("rust-version")) };
}

/** `sha256sum ./*.tar.gz` output, the format earlier releases and updaters use. */
export function checksums(files: File[]): string {
  return files.map((f) => `${f.sha256}  ./${f.name}\n`).sort((a, b) =>
    a.slice(64) < b.slice(64) ? -1 : 1
  ).join("");
}

/** Reject a set that isn't one archive per target from a single source. */
export function checkArchives(
  source: { commit: string; rust: string },
  archives: Archive[],
) {
  for (const target of TARGETS) {
    const count = archives.filter((a) => a.target === target).length;
    if (count !== 1) {
      throw new Error(`Expected one ${target} archive: ${count}`);
    }
  }
  for (const a of archives) {
    if (a.commit !== source.commit || a.rust !== source.rust) {
      throw new Error(
        `${a.name} was built from ${a.commit} with Rust ${a.rust}, not ${source.commit} with ${source.rust}`,
      );
    }
  }
}

/** Reject uploads that differ from the local files, including leftovers. */
export function checkAssets(
  files: File[],
  assets: { name: string; digest?: string | null }[],
) {
  const uploaded = assets.map((a) => `${a.name} ${a.digest}`).sort();
  const expected = files.map((f) => `${f.name} sha256:${f.sha256}`).sort();
  if (uploaded.join("\n") !== expected.join("\n")) {
    throw new Error(
      `The draft's assets don't match the built files. Expected:\n${
        expected.join("\n")
      }\nFound:\n${uploaded.join("\n")}`,
    );
  }
}

const ReleaseView = z.object({
  isDraft: z.boolean(),
  isPrerelease: z.boolean(),
  url: z.url(),
  assets: z.array(
    z.object({ name: z.string(), digest: z.string().nullish() }),
  ),
});
async function viewRelease(c: Context, tag: string) {
  try {
    const { stdout } = await run(c, [
      ...["gh", "release", "view", tag, "--repo", REPO],
      ...["--json", "isDraft,isPrerelease,url,assets"],
    ]);
    return ReleaseView.parse(JSON.parse(stdout));
  } catch (error) {
    // Authentication and network errors must not look like an absent release.
    if (error instanceof Error && error.message.includes("release not found")) {
      return null;
    }
    throw error;
  }
}

/** Pushing the tag starts release.yml too. Two releases must not race. */
async function cancelActions(c: Context, tag: string) {
  const { stdout } = await run(c, [
    ...["gh", "run", "list", "--repo", REPO, "--workflow", "release.yml"],
    ...["--branch", tag, "--json", "databaseId,status"],
  ]);
  const runs = z.array(z.object({ databaseId: z.number(), status: z.string() }))
    .parse(JSON.parse(stdout));
  for (const { databaseId, status } of runs) {
    if (status === "completed") continue;
    await run(c, [
      ...["gh", "run", "cancel", String(databaseId), "--repo", REPO],
    ]);
    c.logger.info("Cancelled GitHub Actions run {id} for {tag}", {
      id: databaseId,
      tag,
    });
  }
}

/** Run git in the control checkout and return its trimmed output. */
async function git(
  c: Context,
  args: string[],
  options: { env?: Record<string, string>; input?: string } = {},
) {
  const { stdout } = await run(c, ["git", ...args], {
    cwd: c.repoDir,
    ...options,
  });
  return stdout.trimEnd();
}

async function remoteRefs(c: Context): Promise<Refs> {
  return parseRefs(
    await git(c, ["ls-remote", "origin", "refs/heads/main", "refs/tags/v*"]),
  );
}

function localMain(c: Context) {
  return git(c, ["rev-parse", "--verify", "refs/heads/main^{commit}"]);
}

let mergeLock: Deno.FsFile | undefined;
let mergePlace: { file: Deno.FsFile; path: string } | undefined;

async function lockFile(c: Context, path: string, waiting?: () => void) {
  const file = await Deno.open(path, { create: true, write: true });
  try {
    while (!await file.tryLock(true)) {
      waiting?.();
      waiting = undefined;
      // Queued merges poll this often too.
      await sleep(50, undefined, { signal: c.signal });
    }
  } catch (error) {
    file.close();
    throw error;
  }
  return file;
}

const isPlace = (name: string) => name.endsWith(".place");

/** Whether a place's owner is still running, as scripts/issue_lifecycle/merge_queue.py decides it. */
async function isLive(path: string) {
  try {
    using file = await Deno.open(path);
    return !await file.tryLock(false);
  } catch (error) {
    if (error instanceof Deno.errors.NotFound) return false;
    throw error;
  }
}

/**
 * Take the last place in the merge queue. Merges behind it wait, because a
 * release never offers them a candidate to test on.
 */
async function joinMergeQueue(c: Context, directory: string) {
  const queue = join(directory, "merge-queue");
  await Deno.mkdir(queue, { recursive: true });
  using _joining = await lockFile(c, join(directory, "merge-queue.lock"));
  let last = 0;
  for await (const { name } of Deno.readDir(queue)) {
    if (isPlace(name)) last = Math.max(last, parseInt(name));
  }
  const path = join(queue, `${String(last + 1).padStart(12, "0")}.place`);
  const hidden = `${path}.new`;
  const file = await lockFile(c, hidden);
  await file.truncate();
  await file.write(new TextEncoder().encode('{"label": "a release"}'));
  // The place appears complete and already locked.
  await Deno.rename(hidden, path);
  return { file, path };
}

/** Wait until every merge that joined the queue earlier has landed or left. */
async function reachFront(c: Context, path: string, waiting: () => void) {
  const queue = dirname(path);
  let notify: (() => void) | undefined = waiting;
  while (true) {
    const names = (await Array.fromAsync(Deno.readDir(queue)))
      .map((entry) => entry.name)
      .filter((name) => isPlace(name) && name < basename(path));
    const live = await Promise.all(names.map((n) => isLive(join(queue, n))));
    if (!live.includes(true)) return;
    notify?.();
    notify = undefined;
    await sleep(50, undefined, { signal: c.signal });
  }
}

/**
 * Wait for earlier local merges, then hold the lock that the issue lifecycle
 * needs to advance main. Swamp runs a workflow's steps in one process, so pin
 * takes the lock and tag releases it. A run that fails in between releases it
 * by exiting.
 */
async function takeMergeLock(c: Context) {
  if (mergeLock) return;
  const common = await git(c, [
    ...["rev-parse", "--path-format=absolute", "--git-common-dir"],
  ]);
  const directory = join(common, "yinz-lifecycle");
  await Deno.mkdir(directory, { recursive: true });
  const waiting = () =>
    c.logger.info("Waiting for a local merge to finish", {});
  try {
    mergePlace = await joinMergeQueue(c, directory);
    await reachFront(c, mergePlace.path, waiting);
    mergeLock = await lockFile(c, join(directory, "merge.lock"), waiting);
  } catch (error) {
    releaseMergeLock();
    throw error;
  }
}

export function releaseMergeLock() {
  mergeLock?.close();
  mergeLock = undefined;
  if (!mergePlace) return;
  try {
    Deno.removeSync(mergePlace.path);
  } catch (error) {
    // An unlocked place no longer counts, so a leftover file does no harm.
    if (!(error instanceof Deno.errors.NotFound)) throw error;
  } finally {
    mergePlace.file.close();
    mergePlace = undefined;
  }
}

/** Local commits are pushed with the tag, so origin's main can't have others. */
async function requirePushable(c: Context, refs: Refs, commit: string) {
  const pushed = refs.get("refs/heads/main");
  try {
    // This also fails if the commit on origin was never fetched.
    await git(c, ["merge-base", "--is-ancestor", `${pushed}`, commit]);
  } catch {
    c.signal.throwIfAborted();
    throw new Error(
      `Origin's main (${pushed}) has commits that local main lacks. Pull, then start a new run`,
    );
  }
}

/** Commit a version bump on top of `base` without touching any checkout or ref. */
async function prepare(
  c: Context,
  base: string,
  from: string,
  to: string,
  workDir: string,
) {
  const paths = (await git(c, ["ls-tree", "-r", "--name-only", base]))
    .split("\n").filter((path) =>
      ["Cargo.toml", "Cargo.lock"].includes(basename(path))
    );
  const entries = await Promise.all(paths.map(async (path) => {
    const { stdout: text } = await run(c, ["git", "show", `${base}:${path}`], {
      cwd: c.repoDir,
    });
    const input = setVersion(path, text, from, to);
    if (input === text) return "";
    const blob = await git(c, ["hash-object", "-w", "--stdin"], { input });
    return `100644 ${blob}\t${path}\n`;
  }));
  const env = { GIT_INDEX_FILE: join(workDir, "index") };
  await git(c, ["read-tree", base], { env });
  await git(c, ["update-index", "--index-info"], {
    env,
    input: entries.join(""),
  });
  const tree = await git(c, ["write-tree"], { env });
  return await git(c, ["commit-tree", tree, "-p", base], {
    input: `Prepare v${to}\n`,
  });
}

async function pin(args: z.infer<typeof PinArgs>, c: Context) {
  if (!args.publish) return await pinMain(args, c);
  await takeMergeLock(c);
  try {
    return await pinMain(args, c);
  } catch (error) {
    releaseMergeLock();
    throw error;
  }
}

async function pinMain(args: z.infer<typeof PinArgs>, c: Context) {
  const base = await localMain(c);
  const refs = await remoteRefs(c);
  if (args.publish) await requirePushable(c, refs, base);
  const manifest = await git(c, ["show", `${base}:Cargo.toml`]);
  const { version: current, rust } = workspacePackage(manifest);
  const tagged = tagCommit(refs, `v${current}`) !== undefined;
  const version = nextVersion(current, args.channel, tagged);
  const tag = `v${version}`;
  if (tagCommit(refs, tag)) {
    throw new Error(`${tag} is already on origin, but main is at ${current}`);
  }
  if (await git(c, ["tag", "--list", tag])) {
    throw new Error(`${tag} exists locally but not on origin. Delete it first`);
  }
  const cache = Deno.env.get("XDG_CACHE_HOME") ||
    join(Deno.env.get("HOME")!, ".cache");
  const workDir = join(cache, "yinz-release", `${tag}-${base.slice(0, 12)}`);
  await Deno.mkdir(join(workDir, "dist"), { recursive: true });
  const commit = version === current
    ? base
    : await prepare(c, base, current, version, workDir);
  await git(c, ["archive", "--output", join(workDir, "source.tar"), commit]);
  c.logger.info("Preparing {tag} from main at {base}", { tag, base });
  return {
    dataHandles: [
      await c.writeResource("source", "source", {
        tag,
        commit,
        base,
        rust,
        prerelease: args.channel === "alpha",
        workDir,
      }),
    ],
  };
}

async function image({ rust }: z.infer<typeof ImageArgs>, c: Context) {
  const name = `localhost/yinz-release-builder:${rust}`;
  const context = join(c.repoDir, "scripts/release");
  const { handles } = await run(c, [
    ...["podman", "build", "--pull=newer", "--tag", name],
    ...["--build-arg", `RUST=${rust}`],
    ...["--file", join(context, "Containerfile"), context],
  ], { log: "image-log" });
  return {
    dataHandles: [
      ...handles,
      await c.writeResource("builder", "builder", { image: name, rust }),
    ],
  };
}

async function build(args: z.infer<typeof BuildArgs>, c: Context) {
  const { target, source, host } = args;
  const script = await Deno.readTextFile(
    join(c.repoDir, "scripts/release/build.sh"),
  );
  const scriptArgs = ["-s", "--", target, source.tag, source.rust];
  const name = `yinz-${target}.tar.gz`;
  const tarball = join(source.workDir, "source.tar");
  const output = join(source.workDir, "dist", name);
  const started = performance.now();
  let handles: Handle[];
  // A failed build keeps its checkout, so a retry continues from it.
  if (host) {
    const remote = `.cache/yinz-release/${basename(source.workDir)}`;
    const ssh = [
      ...["ssh", "-o", "BatchMode=yes", "-o", "ServerAliveInterval=30", host],
    ];
    using file = await Deno.open(tarball);
    await run(c, [...ssh, `mkdir -p ${remote} && tar -xf - -C ${remote}`], {
      input: file.readable,
    });
    ({ handles } = await run(c, [
      ...ssh,
      `cd ${remote} && exec bash ${scriptArgs.join(" ")}`,
    ], { input: script, log: "build-log" }));
    await run(c, [
      ...["scp", "-q", "-o", "BatchMode=yes"],
      ...[`${host}:${remote}/dist/${name}`, output],
    ]);
    await run(c, [...ssh, `rm -rf ${remote}`]);
  } else {
    const checkout = join(source.workDir, target);
    await Deno.mkdir(checkout, { recursive: true });
    await run(c, ["tar", "-xf", tarball, "-C", checkout]);
    ({ handles } = await run(c, [
      ...["podman", "run", "--rm", "--interactive", "--init", "--replace"],
      ...["--name", `yinz-release-${target}`],
      ...["--volume", `${checkout}:/src`, "--workdir", "/src"],
      // Share all of CARGO_HOME: Cargo's download lock sits outside registry/.
      ...[
        "--volume",
        "yinz-release-cargo:/cargo",
        "--env",
        "CARGO_HOME=/cargo",
      ],
      ...["--env", `CARGO_BUILD_JOBS=${LINUX_JOBS}`, "--env", "MOLD_JOBS=1"],
      ...[args.image!, "bash", ...scriptArgs],
    ], { input: script, log: "build-log" }));
    await Deno.rename(join(checkout, "dist", name), output);
    await Deno.remove(checkout, { recursive: true });
  }
  c.logger.info("Built {name} on {host} in {seconds}s", {
    name,
    host: host ?? "this machine",
    seconds: Math.round((performance.now() - started) / 1000),
  });
  return {
    dataHandles: [
      ...handles,
      await c.writeResource("archive", "archive", {
        ...await describe(output),
        target,
        commit: source.commit,
        rust: source.rust,
        builtOn: host ?? args.image,
      }),
    ],
  };
}

async function requireUnchanged(directory: string, files: File[]) {
  for (const file of files) {
    const { sha256 } = await describe(join(directory, file.name));
    if (sha256 !== file.sha256) {
      throw new Error(`${file.name} changed after it was built`);
    }
  }
}

async function assemble(args: z.infer<typeof AssembleArgs>, c: Context) {
  const { source, archives } = args;
  checkArchives(source, archives);
  const directory = join(source.workDir, "dist");
  await requireUnchanged(directory, archives);
  const sums = join(directory, "SHA256SUMS");
  await Deno.writeTextFile(sums, checksums(archives));
  const files = [
    ...archives.map(({ name, sha256, size }) => ({ name, sha256, size })),
    await describe(sums),
  ];
  return {
    dataHandles: [
      await c.writeResource("bundle", "bundle", {
        tag: source.tag,
        commit: source.commit,
        directory,
        files,
      }),
    ],
  };
}

async function tag(args: z.infer<typeof TagArgs>, c: Context) {
  // A resumed run doesn't hold the lock yet.
  await takeMergeLock(c);
  try {
    return await pushTag(args, c);
  } finally {
    releaseMergeLock();
  }
}

/** Push main, the built commit and its tag together, then update local main. */
async function pushTag({ source }: z.infer<typeof TagArgs>, c: Context) {
  const { tag, commit, base } = source;
  const refs = await remoteRefs(c);
  const existing = tagCommit(refs, tag);
  if (existing && existing !== commit) {
    throw new Error(`${tag} on origin names ${existing}, not ${commit}`);
  }
  if (!existing) {
    const head = await localMain(c);
    if (head !== base) {
      throw new Error(
        `Local main moved from ${base} to ${head} since the build. Start a new run`,
      );
    }
    await requirePushable(c, refs, base);
    // Without a local ref, a rejected push leaves nothing to clean up.
    const tagger = await git(c, ["var", "GIT_COMMITTER_IDENT"]);
    const object = await git(c, ["mktag"], {
      input:
        `object ${commit}\ntype commit\ntag ${tag}\ntagger ${tagger}\n\nYinz ${tag}\n`,
    });
    await git(c, [
      ...["push", "--quiet", "--atomic", "origin"],
      ...[`${commit}:refs/heads/main`, `${object}:refs/tags/${tag}`],
    ]);
  }
  const ref = `refs/tags/${tag}`;
  await git(c, ["fetch", "--quiet", "--no-tags", "origin", `${ref}:${ref}`]);
  const checkout = await git(c, [
    ...["for-each-ref", "--format=%(worktreepath)", "refs/heads/main"],
  ]);
  try {
    await git(
      c,
      checkout
        ? ["-C", checkout, "merge", "--quiet", "--ff-only", commit]
        : ["update-ref", "refs/heads/main", commit, base],
    );
  } catch (error) {
    // The push already happened, so an edited manifest here can't stop the release.
    c.logger.warning(
      "Local main is behind origin. Run git merge --ff-only {tag}: {error}",
      { tag, error: String(error) },
    );
  }
  return {
    dataHandles: [await c.writeResource("tagged", "tagged", { tag, commit })],
  };
}

async function publish({ bundle }: z.infer<typeof PublishArgs>, c: Context) {
  const { tag, commit, directory, files } = bundle;
  await requireUnchanged(directory, files);
  await cancelActions(c, tag);
  const existing = await viewRelease(c, tag);
  if (existing && !existing.isDraft) {
    throw new Error(`${tag} is already published: ${existing.url}`);
  }
  const current = tagCommit(await remoteRefs(c), tag);
  if (current !== commit) {
    throw new Error(`${tag} on origin names ${current}, not ${commit}`);
  }
  const release = (...args: string[]) =>
    run(c, ["gh", "release", ...args, "--repo", REPO]);
  const prerelease = tag.includes("-");
  if (!existing) {
    await release(
      ...["create", tag, "--verify-tag", "--draft", "--generate-notes"],
      ...(prerelease ? ["--prerelease"] : []),
    );
  }
  await release(
    "upload",
    tag,
    ...files.map((f) => join(directory, f.name)),
    "--clobber",
  );
  checkAssets(files, (await viewRelease(c, tag))?.assets ?? []);
  await release("edit", tag, "--draft=false", `--prerelease=${prerelease}`);
  const published = await viewRelease(c, tag);
  if (!published || published.isDraft) {
    throw new Error(`GitHub still lists ${tag} as a draft`);
  }
  c.logger.info("Published {url}", { url: published.url });
  try {
    // The run can appear after the first check. It would fail once it found the
    // published release, so a failed cancellation only wastes runner time.
    await cancelActions(c, tag);
  } catch (error) {
    c.logger.warning("Couldn't cancel the Actions run for {tag}: {error}", {
      tag,
      error: String(error),
    });
  }
  return {
    dataHandles: [
      await c.writeResource("release", "release", {
        tag,
        commit,
        url: published.url,
        prerelease: published.isPrerelease,
        files,
      }),
    ],
  };
}

const kept = { lifetime: "infinite", garbageCollection: 20 } as const;

export const behavior = {
  type: "@yinz/release",
  version: "2026.12.30.1",
  globalArguments: z.object({}).strict(),
  resources: {
    source: {
      description: "Inferred tag, commit to build, compiler and work directory",
      schema: Source,
      ...kept,
    },
    builder: {
      description: "Container image for the Linux builds",
      schema: Builder,
      ...kept,
    },
    archive: {
      description: "One packaged target with its checksum and origin",
      schema: Archive,
      ...kept,
    },
    bundle: {
      description: "Checked archives and SHA256SUMS, ready to publish",
      schema: Bundle,
      ...kept,
    },
    tagged: {
      description: "Tag and commit pushed to origin",
      schema: Tagged,
      ...kept,
    },
    release: {
      description: "Published GitHub release",
      schema: Release,
      ...kept,
    },
  },
  files: {
    log: {
      description: "Combined image or build output",
      contentType: "text/plain",
      lifetime: "30d",
      garbageCollection: 10,
      streaming: true,
    },
  },
  methods: {
    pin: {
      kind: "action",
      description:
        "Infer the next version from main, commit its bump off-branch and save the source",
      arguments: PinArgs,
      execute: pin,
    },
    image: {
      kind: "action",
      description: "Build the Linux container image for one Rust version",
      arguments: ImageArgs,
      execute: image,
    },
    build: {
      kind: "action",
      description:
        "Build, package and check one target in the container or on an SSH host",
      arguments: BuildArgs,
      execute: build,
    },
    assemble: {
      kind: "action",
      description:
        "Check that every target came from the pinned source and write SHA256SUMS",
      arguments: AssembleArgs,
      execute: assemble,
    },
    tag: {
      kind: "action",
      description:
        "Push main and the built commit with its annotated tag, then let merges continue",
      arguments: TagArgs,
      execute: tag,
    },
    publish: {
      kind: "action",
      description:
        "Upload to a draft, compare GitHub's checksums, then publish the release",
      arguments: PublishArgs,
      execute: publish,
    },
  },
};
