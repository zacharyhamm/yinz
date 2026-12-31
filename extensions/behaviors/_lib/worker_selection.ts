import { z } from "npm:zod@4.6.7";

/** Yinz's kind syntax (`valid_kind`); only a session knows which kinds are registered. */
export const AgentKindSchema = z.string().regex(
  /^[a-z0-9_-]{1,32}$/,
  "agent kind must be 1-32 lowercase letters, digits, underscores or hyphens",
);

const BuiltinKinds = new Set(["claude", "codex", "muse", "pi", "agy"]);

/** Built-in workers need no session to be known, so they also start without one. */
export function isBuiltinKind(kind: string): boolean {
  return BuiltinKinds.has(kind);
}

/**
 * Refuse a plugin kind that the session's launch-support report does not list
 * as accepting prompts. An absent report means that Yinz predates it.
 */
export function requirePromptKind(
  kind: string,
  session: string,
  promptKinds: string[] | null | undefined,
) {
  if (isBuiltinKind(kind)) return;
  if (promptKinds == null) {
    throw new Error(
      `Session ${session} does not report which agent kinds accept prompts, so agent kind "${kind}" cannot be checked; update Yinz and restart the session`,
    );
  }
  if (!promptKinds.includes(kind)) {
    throw new Error(
      `Agent kind "${kind}" is not registered with prompt support in session ${session}; available kinds: ${
        promptKinds.join(", ") || "none"
      }`,
    );
  }
}

/** Resolved once at start; absent model/effort select provider defaults. */
export const WorkerSelectionSchema = z.object({
  kind: AgentKindSchema,
  model: z.string().trim().min(1).optional(),
  effort: z.string().trim().min(1).optional(),
}).strict();
