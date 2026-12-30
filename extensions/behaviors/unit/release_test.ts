import { join } from "node:path";
import {
  behavior,
  checkArchives,
  checksums,
  type Context,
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

// Stands in for gh and git ls-remote, with GitHub's state in one JSON file.
const FAKE = `#!/usr/bin/env python3
import hashlib, json, os, pathlib, sys
state_path = pathlib.Path(os.environ["RELEASE_TEST_STATE"])
state = json.loads(state_path.read_text())
args = sys.argv[1:]
command = " ".join(args[:2])
if pathlib.Path(sys.argv[0]).name == "git":
    assert args[0] == "ls-remote", args
    print(state["commit"] + "\\t" + args[2] + "^{}")
    sys.exit()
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
    if command == "release create":
        assert "--draft" in args and "--verify-tag" in args, args
        state["release"] = {"isDraft": True, "isPrerelease": "--prerelease" in args,
                            "url": "https://example.test/release", "assets": []}
    elif command == "release upload":
        for path in args[3:args.index("--clobber")]:
            digest = hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()
            if state["corrupt"]:
                digest = "0" * 64
            release["assets"].append({"name": pathlib.Path(path).name, "digest": "sha256:" + digest})
    elif command == "release edit":
        assert "--draft=false" in args, args
        release["isDraft"] = False
    else:
        sys.exit("unexpected command: " + command)
    state_path.write_text(json.dumps(state))
`;

type State = {
  commit: string;
  runs: { databaseId: number; status: string }[];
  release: null | {
    isDraft: boolean;
    isPrerelease: boolean;
    url: string;
    assets: { name: string; digest: string }[];
  };
  corrupt: boolean;
  calls: string[];
};

/** Assemble real files, then publish them to the fake GitHub. */
async function publish(options: {
  tag?: string;
  state?: Partial<State>;
  tamper?: boolean;
  error?: string;
}) {
  const root = await Deno.makeTempDir();
  const path = Deno.env.get("PATH")!;
  try {
    for (const program of ["gh", "git"]) {
      await Deno.writeTextFile(join(root, program), FAKE, { mode: 0o755 });
    }
    const statePath = join(root, "state.json");
    await Deno.writeTextFile(
      statePath,
      JSON.stringify({
        commit: COMMIT,
        runs: [{ databaseId: 1, status: "completed" }],
        release: null,
        corrupt: false,
        calls: [],
        ...options.state,
      }),
    );
    Deno.env.set("PATH", `${root}:${path}`);
    Deno.env.set("RELEASE_TEST_STATE", statePath);
    const written: Record<string, Record<string, unknown>> = {};
    const context: Context = {
      repoDir: root,
      signal: new AbortController().signal,
      logger: { info: () => {} },
      writeResource: (_spec, name, value) => {
        written[name] = value;
        return Promise.resolve({ name });
      },
      createFileWriter: () => {
        throw new Error("Publishing writes no log");
      },
    };
    const tag = options.tag ?? "v1.2.3";
    const source = {
      tag,
      commit: COMMIT,
      rust: "1.2.3",
      prerelease: false,
      workDir: root,
    };
    const dist = join(root, "dist");
    await Deno.mkdir(dist);
    const archives = await Promise.all(TARGETS.map(async (target) => {
      const name = `yinz-${target}.tar.gz`;
      const bytes = new TextEncoder().encode(target);
      await Deno.writeFile(join(dist, name), bytes);
      const digest = await crypto.subtle.digest("SHA-256", bytes);
      return {
        name,
        target,
        commit: COMMIT,
        rust: "1.2.3",
        builtOn: "test",
        size: bytes.length,
        sha256: new Uint8Array(digest).toHex(),
      };
    }));
    await behavior.methods.assemble.execute({ source, archives }, context);
    // The installed sha256sum must accept the file, as users' will.
    const check = await new Deno.Command("sha256sum", {
      args: ["--check", "--strict", "SHA256SUMS"],
      cwd: dist,
    }).output();
    equal(check.success, true);
    if (options.tamper) {
      await Deno.writeTextFile(join(dist, archives[0].name), "changed");
    }
    const run = () =>
      behavior.methods.publish.execute(
        behavior.methods.publish.arguments.parse({ bundle: written.bundle }),
        context,
      );
    if (options.error) await rejects(run, options.error);
    else await run();
    const state: State = JSON.parse(await Deno.readTextFile(statePath));
    return { state, release: written.release };
  } finally {
    Deno.env.set("PATH", path);
    Deno.env.delete("RELEASE_TEST_STATE");
    await Deno.remove(root, { recursive: true });
  }
}

const draft = {
  isDraft: true,
  isPrerelease: false,
  url: "https://example.test/release",
  assets: [],
};

Deno.test("a tag resolves to its commit rather than its tag object", async () => {
  const annotated =
    `${OTHER}\trefs/tags/v1.2.3\n${COMMIT}\trefs/tags/v1.2.3^{}\n`;
  equal(tagCommit(annotated, "v1.2.3"), COMMIT);
  equal(tagCommit(`${OTHER}\trefs/tags/v1.2.3\n`, "v1.2.3"), OTHER);
  await rejects(() => tagCommit("", "v1.2.3"), "Push the tag");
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
  const { pin, build } = behavior.methods;
  for (const tag of ["v1.2.3", "v1.2.3-alpha.4"]) {
    equal(pin.arguments.safeParse({ tag, publish: true }).success, true);
  }
  for (const tag of ["1.2.3", "v1.2", "v1.2.3;id", "v1.2.3-$(id)", "--help"]) {
    equal(pin.arguments.safeParse({ tag, publish: true }).success, false);
  }
  const source = {
    tag: "v1.2.3",
    commit: COMMIT,
    rust: "1.2.3",
    prerelease: false,
    workDir: "/work",
  };
  const target = "aarch64-apple-darwin";
  for (
    const [place, valid] of [
      [{ host: "cube" }, true],
      [{ host: "me@cube.local" }, true],
      [{ host: "-oProxyCommand=id" }, false],
      [{ host: "cube id" }, false],
      [{}, false],
      [{ host: "cube", image: "image" }, false],
    ] as const
  ) {
    const parsed = build.arguments.safeParse({ target, source, ...place });
    equal(parsed.success, valid);
  }
});

Deno.test("publishing uploads to a draft before making it public", async () => {
  const { state, release } = await publish({});
  equal(state.calls, ["create", "upload", "edit"]);
  equal(state.release!.isDraft, false);
  equal(state.release!.assets.length, 4);
  equal(release.prerelease, false);
  equal(release.url, "https://example.test/release");
});

Deno.test("a prerelease tag publishes a prerelease", async () => {
  const { release } = await publish({ tag: "v1.2.3-alpha.1" });
  equal(release.prerelease, true);
});

Deno.test("publishing finishes an existing draft", async () => {
  const { state } = await publish({ state: { release: draft } });
  equal(state.calls, ["upload", "edit"]);
});

Deno.test("publishing refuses before changing GitHub", async () => {
  for (
    const options of [
      {
        state: { release: { ...draft, isDraft: false } },
        error: "already published",
      },
      {
        state: { runs: [{ databaseId: 7, status: "queued" }] },
        error: "gh run cancel 7",
      },
      { state: { commit: OTHER }, error: "Build it again" },
      { tamper: true, error: "changed after it was built" },
    ]
  ) {
    const { state, release } = await publish(options);
    equal(state.calls, []);
    equal(release, undefined);
  }
});

Deno.test("a draft with wrong or leftover assets stays private", async () => {
  const stale = { name: "stale.tar.gz", digest: `sha256:${"0".repeat(64)}` };
  for (
    const state of [
      { corrupt: true },
      { release: { ...draft, assets: [stale] } },
    ]
  ) {
    const result = await publish({ state, error: "assets don't match" });
    equal(result.state.release!.isDraft, true);
    equal(result.state.calls.includes("edit"), false);
  }
});
