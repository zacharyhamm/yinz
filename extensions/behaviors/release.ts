/** Build, check and publish a tagged Yinz release without GitHub's runners. @module */
import { basename, join } from "node:path";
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
const Release = z.object({
  tag: Tag,
  commit: Commit,
  url: z.url(),
  prerelease: z.boolean(),
  files: z.array(File),
});
type File = z.infer<typeof File>;
type Archive = z.infer<typeof Archive>;

const PinArgs = z.object({
  tag: Tag,
  publish: z.boolean().describe("Refuse a tag that can't be published"),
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
const PublishArgs = z.object({ bundle: Bundle }).strict();

type Handle = { name: string };
export interface Context {
  repoDir: string;
  signal: AbortSignal;
  logger: {
    info: (message: string, values: Record<string, unknown>) => void;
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
  input?: string | ReadableStream<Uint8Array>;
  log?: string;
} = {}) {
  c.signal.throwIfAborted();
  const { cwd, input, log } = options;
  const [program, ...args] = log
    ? ["bash", "-c", 'exec "$@" 2>&1', "bash", ...argv]
    : argv;
  const child = new Deno.Command(program, {
    args,
    cwd,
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

/** The commit a pushed tag names, from `git ls-remote` output. */
export function tagCommit(refs: string, tag: string): string {
  const found = new Map(
    refs.split("\n").filter(Boolean).map((line) => {
      const [commit, ref] = line.split("\t");
      return [ref, commit];
    }),
  );
  // An annotated tag's own ref names the tag object; ^{} names its commit.
  const commit = found.get(`refs/tags/${tag}^{}`) ??
    found.get(`refs/tags/${tag}`);
  if (!commit) throw new Error(`Push the tag ${tag} to origin first`);
  return commit;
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

/** Return the draft, if any. Refuse a published tag or a competing Actions run. */
async function requireUnpublished(c: Context, tag: string) {
  const { stdout } = await run(c, [
    ...["gh", "run", "list", "--repo", REPO, "--workflow", "release.yml"],
    ...["--branch", tag, "--json", "databaseId,status"],
  ]);
  const runs = z.array(z.object({ databaseId: z.number(), status: z.string() }))
    .parse(JSON.parse(stdout));
  const active = runs.find((r) => r.status !== "completed");
  if (active) {
    throw new Error(
      `GitHub Actions is also releasing ${tag} (${active.status}). Cancel it first: gh run cancel ${active.databaseId} --repo ${REPO}`,
    );
  }
  const release = await viewRelease(c, tag);
  if (release && !release.isDraft) {
    throw new Error(`${tag} is already published: ${release.url}`);
  }
  return release;
}

async function remoteCommit(c: Context, tag: string) {
  const ref = `refs/tags/${tag}`;
  const { stdout } = await run(c, [
    ...["git", "ls-remote", "origin", ref, `${ref}^{}`],
  ], { cwd: c.repoDir });
  return tagCommit(stdout, tag);
}

async function pin(args: z.infer<typeof PinArgs>, c: Context) {
  const { tag } = args;
  if (args.publish) await requireUnpublished(c, tag);
  const commit = await remoteCommit(c, tag);
  const git = (...args: string[]) =>
    run(c, ["git", ...args], { cwd: c.repoDir });
  await git("fetch", "--quiet", "--no-tags", "origin", `refs/tags/${tag}`);
  const manifest = await git("show", `${commit}:Cargo.toml`);
  const { version, rust } = workspacePackage(manifest.stdout);
  if (tag !== `v${version}`) {
    throw new Error(`${tag} names a commit whose version is ${version}`);
  }
  const cache = Deno.env.get("XDG_CACHE_HOME") ||
    join(Deno.env.get("HOME")!, ".cache");
  const workDir = join(cache, "yinz-release", `${tag}-${commit.slice(0, 12)}`);
  await Deno.mkdir(join(workDir, "dist"), { recursive: true });
  await git("archive", "--output", join(workDir, "source.tar"), commit);
  return {
    dataHandles: [
      await c.writeResource("source", "source", {
        tag,
        commit,
        rust,
        prerelease: tag.includes("-"),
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

async function publish({ bundle }: z.infer<typeof PublishArgs>, c: Context) {
  const { tag, commit, directory, files } = bundle;
  await requireUnchanged(directory, files);
  const draft = await requireUnpublished(c, tag);
  const current = await remoteCommit(c, tag);
  if (current !== commit) {
    throw new Error(
      `${tag} moved from ${commit} to ${current}. Build it again`,
    );
  }
  const release = (...args: string[]) =>
    run(c, ["gh", "release", ...args, "--repo", REPO]);
  const prerelease = tag.includes("-");
  if (!draft) {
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
      description: "Pinned tag, commit and compiler, and the work directory",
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
        "Check a pushed tag against its version and any existing release, then save its source",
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
    publish: {
      kind: "action",
      description:
        "Upload to a draft, compare GitHub's checksums, then publish the release",
      arguments: PublishArgs,
      execute: publish,
    },
  },
};
