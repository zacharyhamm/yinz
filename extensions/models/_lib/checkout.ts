/** Git and process operations for the branch cleanup model. */
import { setTimeout } from "node:timers/promises";

export interface Context {
  signal: AbortSignal;
  repoDir: string;
  globalArgs: Record<string, unknown>;
  logger: { info(message: string): void };
  readResource(name: string): Promise<Record<string, unknown> | null>;
  writeResource(
    spec: string,
    name: string,
    value: Record<string, unknown>,
  ): Promise<{ name: string; version?: number }>;
}

export async function exec(
  { signal }: Context,
  cwd: string,
  [program, ...args]: string[],
) {
  signal.throwIfAborted();
  // Git hooks export repository-local overrides that take precedence over cwd.
  const env = program === "git"
    ? {
      PATH: Deno.env.get("PATH") ?? "/usr/bin:/bin",
      HOME: Deno.env.get("HOME") ?? "/",
      GIT_TERMINAL_PROMPT: "0",
      GIT_EDITOR: "true",
      GIT_PAGER: "cat",
    }
    : undefined;
  const result = await new Deno.Command(program, {
    args,
    cwd,
    stdin: "null",
    stdout: "piped",
    stderr: "piped",
    clearEnv: program === "git",
    env,
    signal,
  }).output();
  signal.throwIfAborted();
  const decoder = new TextDecoder("utf-8", { fatal: true });
  return {
    exitCode: result.code,
    stdout: decoder.decode(result.stdout),
    stderr: decoder.decode(result.stderr),
  };
}

export async function git(c: Context, cwd: string, args: string[]) {
  const result = await exec(c, cwd, ["git", ...args]);
  if (result.exitCode !== 0) {
    throw new Error(
      `git ${args[0]} failed (${result.exitCode}): ${result.stderr}`,
    );
  }
  return result.stdout.replace(/\n$/, "");
}

export class LockTimeout extends Error {}

// Cooperate with existing checkout locks. Never unlink a lock file while
// another process might have its inode open.
export async function withCheckoutLock<T>(
  c: Context,
  path: string,
  action: () => Promise<T>,
  timeoutMs = 5_000,
): Promise<T> {
  const dir = await git(c, path, ["rev-parse", "--absolute-git-dir"]);
  return withFileLock(c, `${dir}/yinz-workflow.lock`, action, timeoutMs);
}

export async function withFileLock<T>(
  c: Context,
  path: string,
  action: () => Promise<T>,
  timeoutMs = 5_000,
): Promise<T> {
  using file = await Deno.open(path, {
    create: true,
    write: true,
  });
  const deadline = performance.now() + timeoutMs;
  while (!await file.tryLock(true)) {
    const left = deadline - performance.now();
    if (left <= 0) throw new LockTimeout(path);
    await setTimeout(Math.min(left, 100), undefined, { signal: c.signal });
  }
  c.signal.throwIfAborted();
  return await action();
}
