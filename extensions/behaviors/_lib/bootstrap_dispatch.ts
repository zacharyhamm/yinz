/** Private live channel to the pinned local Git waiter. */
import { dirname, join } from "node:path";
import { z } from "npm:zod@4.6.7";

export const bootstrapPinPath = () => Deno.env.get("YINZ_LEGACY_BOOTSTRAP_PIN");

// The adapter embeds a fresh value in the pinned source before Swamp compiles it.
const sourceIdentity = "";

const Manifest = z.object({
  sourceIdentity: z.string(),
  control: z.string(),
  workspace: z.string(),
  item: z.number(),
  tools: z.object({ "python3.12": z.object({ path: z.string() }) }),
});

export async function bootstrapTarget(expectedName: string) {
  const path = bootstrapPinPath();
  if (!path) return;
  const pin = Manifest.parse(JSON.parse(await Deno.readTextFile(path)));
  if (!sourceIdentity || pin.sourceIdentity !== sourceIdentity) {
    throw new Error("Swamp did not load the pinned bootstrap behavior source");
  }
  const issueKey = `${pin.workspace}/${pin.item}`;
  const localName = `issue-${pin.workspace}-${pin.item}`;
  const name = localName.length <= 64 ? localName : `issue-${
    [
      ...new Uint8Array(
        await crypto.subtle.digest(
          "SHA-256",
          new TextEncoder().encode(pin.workspace),
        ),
      ),
    ].map((b) => b.toString(16).padStart(2, "0")).join("").slice(0, 24)
  }-${pin.item}`;
  if (expectedName !== name) throw new Error("Bootstrap issue name mismatch");
  return { path, pin, issueKey };
}

type BootstrapContext = {
  repoDir: string;
  modelId: string;
  definition: { name: string };
  globalArgs: { workspace: string; itemId: number };
  signal: AbortSignal;
  logger: { info: (message: string, values: Record<string, unknown>) => void };
};

export async function openBootstrap(context: BootstrapContext) {
  const target = await bootstrapTarget(context.definition.name);
  if (!target) throw new Error("Guarded operation requires a pinned dispatch");
  if (
    target.pin.control !== await Deno.realPath(context.repoDir) ||
    target.issueKey !==
      `${context.globalArgs.workspace}/${context.globalArgs.itemId}`
  ) throw new Error("Bootstrap issue or control checkout mismatch");
  context.signal.throwIfAborted();
  const python = target.pin.tools["python3.12"].path;
  const adapter = join(
    dirname(target.path),
    "scripts/issue_lifecycle/legacy_merge_bootstrap.py",
  );
  const child = new Deno.Command(python, {
    args: ["-I", "-B", adapter, "waiter", target.path],
    cwd: context.repoDir,
    stdin: "piped",
    stdout: "piped",
    stderr: "piped",
  }).spawn();
  const writer = child.stdin.getWriter();
  const reader = child.stdout.pipeThrough(new TextDecoderStream()).getReader();
  const diagnostics = new Response(child.stderr).text().catch(() => "");
  let buffer = "";
  const stop = () => writer.close().catch(() => {});
  context.signal.addEventListener("abort", stop, { once: true });
  if (context.signal.aborted) void stop();
  async function request(data: Record<string, unknown>): Promise<unknown> {
    context.signal.throwIfAborted();
    await writer.write(
      new TextEncoder().encode(
        JSON.stringify({ ...data, repoPath: context.repoDir }) + "\n",
      ),
    );
    while (true) {
      while (!buffer.includes("\n")) {
        const next = await reader.read();
        if (next.done) {
          throw new Error(`Pinned waiter terminated: ${await diagnostics}`);
        }
        buffer += next.value;
      }
      const boundary = buffer.indexOf("\n");
      const line = buffer.slice(0, boundary);
      buffer = buffer.slice(boundary + 1);
      const reply = z.union([
        z.object({ notice: z.string() }),
        z.object({ error: z.string() }),
        z.object({ result: z.unknown() }),
      ]).parse(JSON.parse(line));
      context.signal.throwIfAborted();
      if ("notice" in reply) {
        context.logger.info("{bootstrap}", { bootstrap: reply.notice });
        continue;
      }
      if ("error" in reply) throw new Error(reply.error);
      return reply.result;
    }
  }
  async function close() {
    context.signal.removeEventListener("abort", stop);
    await stop();
    await child.status;
    await reader.cancel();
    await diagnostics;
  }
  try {
    const metadata = z.object({ pin: z.string(), waiver: z.string() }).parse(
      await request({
        action: "bootstrap-bind",
        workspace: context.globalArgs.workspace,
        itemId: context.globalArgs.itemId,
        modelId: context.modelId,
      }),
    );
    return {
      ...metadata,
      dispatch: [
        python,
        "-I",
        "-B",
        adapter,
        "dispatch",
        target.path,
        "--item",
        String(target.pin.item),
      ],
      request,
      close,
    };
  } catch (error) {
    await close();
    throw error;
  }
}
