import { invoke } from "@tauri-apps/api/core";
import { visibleSessions, type Session } from "./sessions.ts";
import { updateTasks } from "./tasks.ts";
import "./style.css";

function element<T extends HTMLElement>(id: string): T {
  return document.getElementById(id) as T;
}

const search = element<HTMLInputElement>("search");
const provider = element<HTMLSelectElement>("provider");
const status = element<HTMLSelectElement>("status");
const refresh = element<HTMLButtonElement>("refresh");
const template = element<HTMLTemplateElement>("session-template");
let sessions: Session[] = [];
let loading = false;

function render() {
  element("total").textContent = String(sessions.length);
  element("busy").textContent = String(
    sessions.filter((session) => session.status === "busy").length,
  );
  element("waiting").textContent = String(
    sessions.filter((session) => session.status === "waiting").length,
  );
  const visible = visibleSessions(
    sessions,
    search.value,
    provider.value,
    status.value,
  );
  element("count").textContent = String(visible.length);
  const cards = visible.map((session) => {
    const card = template.content.firstElementChild!.cloneNode(
      true,
    ) as HTMLElement;
    function text(selector: string, value: string) {
      card.querySelector(selector)!.textContent = value;
    }
    const label = session.provider === "claude" ? "Claude Code" : "Pi";
    text(".agent-icon", session.provider === "claude" ? "✳" : "π");
    card.querySelector(".agent-icon")!.classList.add(session.provider);
    text(".agent-label", label);
    text(
      "h3",
      session.name ||
        session.cwd.split("/").filter(Boolean).at(-1) ||
        `${label} session`,
    );
    text(".project", session.cwd || "Project path unavailable");
    card.querySelector(".project")!.setAttribute("title", session.cwd);
    text(".badge", session.status[0].toUpperCase() + session.status.slice(1));
    card.querySelector(".badge")!.classList.add(session.status);
    text(
      ".preview p",
      session.preview ||
        (session.status === "unknown"
          ? "Connect hooks to see this session’s latest message."
          : "No text messages yet."),
    );
    text(".reason", session.reason);
    const eventTime =
      session.updatedAt === null
        ? ""
        : ` · Last event ${new Date(session.updatedAt).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })}`;
    text(".process", `PID ${session.pid} · Up ${session.uptime}${eventTime}`);
    return card;
  });
  element("sessions").replaceChildren(...cards);
  element("empty").hidden = visible.length > 0;
  element("empty").querySelector("h3")!.textContent = sessions.length
    ? "No matching sessions"
    : "No running sessions";
  element("empty").querySelector("p")!.textContent = sessions.length
    ? "Try a different search or filter."
    : "Start Claude Code or Pi in a terminal. They’ll show up here.";
  const announcement = `${visible.length} sessions shown; ${element("busy").textContent} busy, ${element("waiting").textContent} waiting.`;
  if (element("results").textContent !== announcement)
    element("results").textContent = announcement;
}

async function update() {
  if (loading) return;
  loading = true;
  refresh.disabled = true;
  try {
    const snapshot = await invoke<{ sessions: Session[]; warnings: string[] }>(
      "list_sessions",
    );
    sessions = snapshot.sessions;
    element("error").hidden = true;
    element("warnings").textContent = snapshot.warnings.join(" ");
    element("warnings").hidden = !snapshot.warnings.length;
    element("connection").textContent = "Live · on this Mac";
    element("connection").classList.add("live");
    render();
  } catch (error) {
    element("connection").textContent = "Paused · retrying";
    element("connection").classList.remove("live");
    element("error").textContent =
      `Could not refresh. Any shown sessions are stale. ${String(error)}`;
    element("error").hidden = false;
  } finally {
    loading = false;
    refresh.disabled = false;
  }
}

for (const input of [search, provider, status])
  input.addEventListener("input", render);
refresh.addEventListener("click", () => void update());
async function poll() {
  await Promise.all([update(), updateTasks()]);
  window.setTimeout(() => void poll(), 2000);
}
void poll();
