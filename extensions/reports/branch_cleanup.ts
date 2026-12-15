/** Worktrees and branches the cleanup kept, and the work that kept them. @module */
import { z } from "npm:zod@4.3.6";
import { Entry, Result } from "../models/branch_cleanup.ts";

type Entry = z.infer<typeof Entry>;
const cell = (value: string) =>
    value.replace(/[|\\`*_\[\]<>]/g, "\\$&").replace(/\n/g, " ");
const name = (e: Entry) => e.branch ? cell(e.branch) : "(detached)";
const where = (e: Entry) => e.worktree ? cell(e.worktree) : "";
const short = (sha: string) => sha.slice(0, 9);
const LIST = 5;

function holding(e: Entry) {
    const lines = [`### ${name(e)}`, ""];
    if (e.worktree) lines.push(`Worktree: ${cell(e.worktree)}`, "");
    if (e.changes) {
        const c = e.changes;
        lines.push(
            `Uncommitted: ${c.staged} staged, ${c.unstaged} unstaged, ${c.untracked} untracked` +
                (c.conflicted ? `, ${c.conflicted} conflicted` : ""),
            "",
            ...c.files.slice(0, LIST).map((f) => `- ${cell(f)}`),
            ...(c.files.length > LIST
                ? [`- … ${c.files.length - LIST} more`]
                : []),
            "",
        );
    }
    if (e.operations.length) {
        lines.push(`In progress: ${e.operations.join(", ")}`, "");
    }
    if (e.commits.length) {
        lines.push(
            `Unique commits: ${e.commits.length}`,
            "",
            ...e.commits.slice(0, LIST).map((c) =>
                `- ${short(c.sha)} ${cell(c.subject)}`
            ),
            ...(e.commits.length > LIST
                ? [`- … ${e.commits.length - LIST} more`]
                : []),
            "",
        );
    }
    return lines;
}

function users(e: Entry) {
    if (!e.users.length) return "";
    const commands = [
        ...new Set(e.users.map((u) => u.command || String(u.pid))),
    ];
    return `: ${e.users.length} process${e.users.length === 1 ? "" : "es"} (${
        commands.slice(0, LIST).map(cell).join(", ")
    }${commands.length > LIST ? ", …" : ""})`;
}

const WORK = ["unique-commits", "uncommitted-changes", "operation-in-progress"];

export function render(result: z.infer<typeof Result>) {
    const work = result.entries.filter((e) =>
        e.reasons.some((r) => WORK.includes(r))
    );
    const removed = result.entries.filter((e) =>
        e.action === "removed" || e.action === "would-remove"
    );
    const skipped = result.entries.filter((e) =>
        e.action === "failed" ||
        (e.reasons.length && !e.reasons.some((r) => WORK.includes(r)))
    );
    const verb = result.dryRun ? "Would remove" : "Removed";
    const lines = [
        `# Branch cleanup${result.dryRun ? " (dry run)" : ""}`,
        "",
        `Target: \`${result.targetBranch}\` at ${short(result.target)} in ${
            cell(result.repo)
        }`,
        "",
        `${verb} ${removed.length}; ${work.length} hold work; ${skipped.length} skipped.`,
        "",
    ];
    if (result.inUseCheck === "unavailable") {
        lines.push(
            "**Warning:** could not list process working directories, so every worktree was kept.",
            "",
        );
    }
    lines.push("## Holding work", "");
    if (work.length) {
        lines.push(
            "| Branch | Worktree | Unique commits | Staged | Unstaged | Untracked |",
            "|---|---|---|---|---|---|",
            ...work.map((e) =>
                `| ${name(e)} | ${where(e)} | ${e.commits.length} | ${
                    e.changes?.staged ?? 0
                } | ${e.changes?.unstaged ?? 0} | ${
                    e.changes?.untracked ?? 0
                } |`
            ),
            "",
            ...work.flatMap(holding),
        );
    } else lines.push("None.", "");
    if (skipped.length) {
        lines.push(
            "## Merged but skipped",
            "",
            "| Branch | Worktree | Why |",
            "|---|---|---|",
            ...skipped.map((e) =>
                `| ${name(e)} | ${where(e)} | ${
                    e.error ? cell(e.error) : e.reasons.join(", ") + users(e)
                } |`
            ),
            "",
        );
    }
    lines.push(`## ${verb}`, "");
    if (removed.length || result.stale.length) {
        lines.push(
            ...removed.map((e) =>
                `- ${name(e)}${e.worktree ? " and " + where(e) : ""}`
            ),
            ...result.stale.map((p) => `- stale worktree record ${cell(p)}`),
            "",
        );
    } else lines.push("Nothing.", "");
    return lines.join("\n");
}

export const report = {
    name: "@hammz/branch-cleanup",
    description:
        "Worktrees and branches removed by prune_merged, and the ones holding uncommitted changes or unique commits",
    scope: "workflow",
    labels: ["git", "cleanup"],
    execute: async (context: {
        stepExecutions: Array<{
            modelType: string;
            modelId: string;
            dataHandles: Array<
                { name: string; version: number; specName?: string }
            >;
        }>;
        dataRepository: {
            getContent(
                type: string,
                id: string,
                name: string,
                version: number,
            ): Promise<Uint8Array | null>;
        };
    }) => {
        const results = [];
        for (const step of context.stepExecutions) {
            for (const handle of step.dataHandles) {
                if (
                    (handle.specName ?? handle.name) !== "branchCleanup" &&
                    handle.name !== "branch-cleanup"
                ) continue;
                const raw = await context.dataRepository.getContent(
                    step.modelType,
                    step.modelId,
                    handle.name,
                    handle.version,
                );
                if (raw) {
                    results.push(
                        Result.parse(JSON.parse(new TextDecoder().decode(raw))),
                    );
                }
            }
        }
        return {
            markdown: results.length
                ? results.map(render).join("\n\n")
                : "# Branch cleanup\n\nNo cleanup result was produced.\n",
            json: { results },
        };
    },
};
