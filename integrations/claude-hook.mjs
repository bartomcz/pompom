import { execFileSync } from "node:child_process";
import { readSync } from "node:fs";
import { basename } from "node:path";
import { fileURLToPath } from "node:url";
import { createReporter, shortText } from "./reporter.mjs";

export function findClaudePid(output, parentPid) {
  const processes = new Map(
    output
      .trim()
      .split("\n")
      .map((line) => {
        const [, pid, parent, command] =
          line.match(/^\s*(\d+)\s+(\d+)\s+(.+)$/) ?? [];
        return [
          Number(pid),
          { parent: Number(parent), command: command ?? "" },
        ];
      }),
  );
  const visited = new Set();
  while (parentPid > 1 && !visited.has(parentPid)) {
    visited.add(parentPid);
    const entry = processes.get(parentPid);
    if (!entry) return undefined;
    const [executable, script] = entry.command.split(/\s+/);
    if (
      basename(executable) === "claude" ||
      (["node", "nodejs"].includes(basename(executable)) &&
        script?.endsWith("/@anthropic-ai/claude-code/cli.js"))
    )
      return parentPid;
    parentPid = entry.parent;
  }
}

export function updateClaude(input, previous) {
  if (input.agent_id) return undefined;
  const next = { ...previous };
  const event = input.hook_event_name;
  switch (event) {
    case "SessionEnd":
      return null;
    case "SessionStart":
      if (input.source === "compact")
        return { ...next, status: "busy", reason: "Compaction finished" };
      next.status = "waiting";
      next.reason = "Ready for input";
      if (shortText(input.session_title))
        next.name = shortText(input.session_title);
      break;
    case "UserPromptSubmit":
      next.status = "busy";
      next.reason = "Agent running";
      next.preview = shortText(input.prompt);
      next.name ||= next.preview;
      break;
    case "PermissionRequest":
    case "Elicitation":
      next.status = "waiting";
      next.reason =
        event === "PermissionRequest"
          ? "Permission needed in terminal"
          : "Answer needed in terminal";
      break;
    case "PreToolUse":
      next.status = input.tool_name === "AskUserQuestion" ? "waiting" : "busy";
      next.reason =
        next.status === "waiting"
          ? "Answer needed in terminal"
          : "Agent running";
      break;
    case "PostToolUse":
    case "PostToolUseFailure":
    case "ElicitationResult":
    case "PreCompact":
      next.status = input.is_interrupt ? "waiting" : "busy";
      next.reason = input.is_interrupt
        ? "Interrupted; ready for input"
        : "Agent running";
      break;
    case "Stop":
    case "StopFailure":
      next.status = "waiting";
      next.reason =
        event === "StopFailure"
          ? "Run failed; check terminal"
          : "Turn ended; ready for input";
      next.preview = shortText(input.last_assistant_message) || next.preview;
      break;
    case "Notification":
      if (
        [
          "permission_prompt",
          "elicitation_dialog",
          "elicitation_url_dialog",
          "idle_prompt",
          "agent_needs_input",
        ].includes(input.notification_type)
      ) {
        next.status = "waiting";
        next.reason =
          input.notification_type === "idle_prompt"
            ? "Ready for input"
            : "Answer needed in terminal";
      } else return undefined;
      break;
    default:
      return undefined;
  }
  return next;
}

function readInput() {
  const chunks = [];
  const buffer = Buffer.alloc(65536);
  let size = 0;
  for (;;) {
    const count = readSync(0, buffer, 0, buffer.length, null);
    if (!count) break;
    size += count;
    if (size > 2 * 1024 * 1024) throw new Error("Hook payload too large");
    chunks.push(Buffer.from(buffer.subarray(0, count)));
  }
  return JSON.parse(Buffer.concat(chunks).toString("utf8"));
}

export function main() {
  try {
    const input = readInput();
    if (
      !input ||
      input.agent_id ||
      typeof input.session_id !== "string" ||
      input.session_id.length > 512
    )
      return;
    const processes = execFileSync(
      "/bin/ps",
      ["-x", "-o", "pid=,ppid=,command="],
      {
        encoding: "utf8",
        timeout: 1000,
        maxBuffer: 8 * 1024 * 1024,
      },
    );
    const pid = findClaudePid(processes, process.ppid);
    if (!pid) throw new Error("Claude ancestor not found");
    const reporter = createReporter("claude", pid);
    const next = updateClaude(input, reporter.read(input.session_id));
    if (next === null) reporter.remove();
    else if (next)
      reporter.write({
        ...next,
        sessionId: input.session_id,
        cwd: typeof input.cwd === "string" ? input.cwd : "",
        sessionFile: typeof input.transcript_path === "string" ? input.transcript_path : null,
      });
  } catch {
    // Observability must never block prompts, permissions, or tool execution.
    console.warn(
      "Pompom: could not report Claude status. Check hooks and ~/.pompom permissions.",
    );
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main();
