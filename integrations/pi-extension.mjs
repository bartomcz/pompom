import { createReporter, shortText } from "./reporter.mjs";

function messageText(message) {
  if (typeof message?.content === "string") return shortText(message.content);
  return shortText(
    message?.content
      ?.filter((part) => part.type === "text")
      .map((part) => part.text)
      .join(" "),
  );
}

export default function pompom(pi) {
  let reporter;
  let record;
  let busy = false;
  let compacting = false;
  let promptOpen = false;
  let warned = false;

  function publish(ctx, change = {}) {
    try {
      if (!reporter || !record) return;
      record = {
        ...record,
        ...change,
        cwd: ctx.cwd,
        sessionFile: ctx.sessionManager.getSessionFile?.() ?? null,
        name:
          shortText(ctx.sessionManager.getSessionName()) ||
          (change.name ?? record.name),
      };
      reporter.write(record);
    } catch {
      if (!warned)
        console.warn(
          "Pompom: cannot publish session status. Check ~/.pompom permissions.",
        );
      warned = true;
    }
  }

  function status(ctx) {
    publish(ctx, {
      status: promptOpen || !(busy || compacting) ? "waiting" : "busy",
      reason: promptOpen
        ? "Answer needed in terminal"
        : compacting
          ? "Compacting conversation"
          : busy
            ? "Agent running"
            : "Ready for input",
    });
  }

  function conversation(ctx) {
    const messages = ctx.sessionManager
      .getBranch()
      .filter(
        (entry) =>
          entry.type === "message" &&
          ["user", "assistant"].includes(entry.message.role),
      );
    return {
      name: messageText(
        messages.find((entry) => entry.message.role === "user")?.message,
      ),
      preview:
        messages
          .map((entry) => messageText(entry.message))
          .filter(Boolean)
          .at(-1) || "",
    };
  }

  pi.on("session_start", (_event, ctx) => {
    try {
      reporter = createReporter("pi");
      record = {
        sessionId: ctx.sessionManager.getSessionId(),
        ...conversation(ctx),
      };
      busy = !ctx.isIdle();
      status(ctx);
    } catch {
      console.warn("Pompom: cannot initialize session reporting.");
    }
  });
  pi.on("before_agent_start", (_event, ctx) => {
    busy = true;
    status(ctx);
  });
  pi.on("agent_start", (_event, ctx) => {
    busy = true;
    status(ctx);
  });
  // agent_end is not idle: automatic retries and queued continuations may follow.
  pi.on("agent_settled", (_event, ctx) => {
    busy = false;
    status(ctx);
  });
  pi.on("session_before_compact", (_event, ctx) => {
    compacting = true;
    status(ctx);
  });
  for (const event of ["session_compact", "session_compact_failed"]) {
    pi.on(event, (_event, ctx) => {
      compacting = false;
      status(ctx);
    });
  }
  pi.on("session_tree", (_event, ctx) => publish(ctx, conversation(ctx)));
  pi.on("ui_prompt_start", (_event, ctx) => {
    promptOpen = true;
    status(ctx);
  });
  pi.on("ui_prompt_end", (_event, ctx) => {
    promptOpen = false;
    status(ctx);
  });
  pi.on("message_end", (event, ctx) => {
    if (!["user", "assistant"].includes(event.message.role)) return;
    const text = messageText(event.message);
    if (text) publish(ctx, { preview: text, name: record?.name || text });
  });
  pi.on("session_info_changed", (event, ctx) => {
    publish(ctx, { name: shortText(event.name) || conversation(ctx).name });
  });
  pi.on("session_shutdown", () => {
    try {
      reporter?.remove();
    } catch {
      console.warn("Pompom: cannot remove session metadata.");
    }
    reporter = undefined;
    record = undefined;
  });
}
