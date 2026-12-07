import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import {
  agentName,
  groupChats,
  projectName,
  type Agent,
  type Chat,
  type Overview,
  type Profile,
  type TerminalInfo,
} from "./model";
import { piResumeReport } from "./terminal-protocol";
import "@xterm/xterm/css/xterm.css";
import "./style.css";

function el<T extends HTMLElement = HTMLElement>(id: string): T {
  const element = document.getElementById(id);
  if (!element) throw new Error(`Missing element: ${id}`);
  return element as T;
}

const search = el<HTMLInputElement>("search");
const chatList = el("chat-list");
const openList = el("open-terminals");
const area = el("terminal-area");
const empty = el("empty-state");
const newDialog = el<HTMLDialogElement>("new-dialog");
const profilesDialog = el<HTMLDialogElement>("profiles-dialog");
const deleteProfileDialog = el<HTMLDialogElement>("delete-profile-dialog");
let profiles: Profile[] = [];
let returnToNewChat = false;
let savingProfile = false;
const conflictDialog = el<HTMLDialogElement>("conflict-dialog");
const quitDialog = el<HTMLDialogElement>("quit-dialog");
const views = new Map<string, View>();
let snapshot: Overview = {
  chats: [],
  terminals: [],
  warnings: [],
  claudeAvailable: false,
  piAvailable: false,
};
let activeId: string | null = null;
let selectedKey: string | null = null;
let opening = false;
let refreshing = false;
let quitting = false;
let pendingConflict: { chat: Chat; conflicts: Conflict[] } | null = null;
try {
  selectedKey = localStorage.getItem("selected-chat");
} catch {
  /* Selection persistence is optional. */
}

type TerminalEvent =
  | { type: "data"; sequence: number; data: number[] }
  | { type: "exit"; code: number | null }
  | { type: "error"; message: string };
interface Conflict {
  pid: number;
  started: number;
  verified: boolean;
}
interface OpenResult {
  terminal: TerminalInfo | null;
  conflicts: Conflict[];
}
interface View {
  info: TerminalInfo | null;
  pane: HTMLDivElement;
  terminal: Terminal;
  fit: FitAddon;
  channel: Channel<TerminalEvent>;
  ready: Promise<TerminalInfo>;
  resolve: (info: TerminalInfo) => void;
  reject: (error: unknown) => void;
  token: string;
  disposed: boolean;
  reports: Promise<void>;
  input: Promise<void>;
  inputQueued: number;
  observer: ResizeObserver;
}

function notice(message: string, error = false) {
  const node = el("notice");
  node.textContent = message;
  node.hidden = !message;
  node.classList.toggle("error", error);
}

function remember(key: string | null) {
  selectedKey = key;
  try {
    if (key) localStorage.setItem("selected-chat", key);
    else localStorage.removeItem("selected-chat");
  } catch {
    /* App remains usable without local storage. */
  }
}

function button(
  title: string,
  subtitle: string,
  selected: boolean,
  action: () => void,
): HTMLButtonElement {
  const node = document.createElement("button");
  node.className = "chat";
  node.setAttribute("aria-pressed", String(selected));
  node.title = `${title}\n${subtitle}`;
  const name = document.createElement("span");
  name.className = "chat-title";
  name.textContent = title;
  const details = document.createElement("span");
  details.className = "chat-detail";
  details.textContent = subtitle;
  node.append(name, details);
  node.addEventListener("click", action);
  return node;
}

function renderLists() {
  const focused =
    document.activeElement instanceof HTMLElement
      ? document.activeElement.dataset.focus
      : undefined;
  const expanded = new Map(
    [...chatList.querySelectorAll("details")].map((node) => [
      node.dataset.project,
      node.open,
    ]),
  );
  openList.replaceChildren();
  for (const info of snapshot.terminals) {
    const node = button(
      info.title,
      `${info.running ? "● Running" : "○ Exited"} · ${agentName(info.agent)} · ${projectName(info.project)}`,
      activeId === info.id,
      () => {
        void activate(info).catch((error) => notice(String(error), true));
      },
    );
    node.dataset.focus = `terminal:${info.id}`;
    openList.append(node);
  }
  if (!snapshot.terminals.length) {
    const text = document.createElement("p");
    text.className = "muted small list-empty";
    text.textContent = "No agents started in Pompom.";
    openList.append(text);
  }
  el("running-count").textContent =
    `${snapshot.terminals.filter((t) => t.running).length} running`;
  chatList.replaceChildren();
  const groups = groupChats(snapshot.chats, search.value);
  for (const [project, chats] of groups) {
    const group = document.createElement("details");
    group.dataset.project = project;
    group.open = search.value.trim() ? true : (expanded.get(project) ?? true);
    const summary = document.createElement("summary");
    summary.textContent = `${projectName(project)} · ${chats.length}`;
    summary.title = project;
    group.append(summary);
    for (const chat of chats) {
      const running = snapshot.terminals.some(
        (t) => t.running && t.chatKey === chat.key,
      );
      const date = new Date(chat.modified * 1000).toLocaleDateString(
        undefined,
        { month: "short", day: "numeric" },
      );
      const node = button(
        chat.title,
        `${running ? "● " : ""}${agentName(chat.agent)} · ${date}`,
        selectedKey === chat.key,
        () => {
          void openChat(chat);
        },
      );
      node.dataset.focus = chat.key;
      group.append(node);
    }
    chatList.append(group);
  }
  if (!groups.length) {
    const text = document.createElement("p");
    text.className = "muted list-empty";
    text.textContent = search.value.trim()
      ? "No matching conversations."
      : "No saved conversations found. Start a new chat.";
    chatList.append(text);
  }
  if (focused)
    [...document.querySelectorAll<HTMLElement>("[data-focus]")]
      .find((node) => node.dataset.focus === focused)
      ?.focus();
  el("agent-status").textContent =
    `Claude Code ${snapshot.claudeAvailable ? "✓" : "not found"} · Pi ${snapshot.piAvailable ? "✓" : "not found"}`;
  const projects = el<HTMLDataListElement>("projects");
  projects.replaceChildren(
    ...[...new Set(snapshot.chats.map((c) => c.project))]
      .sort()
      .map((project) => {
        const option = document.createElement("option");
        option.value = project;
        return option;
      }),
  );
}

function renderWorkspace() {
  const view = activeId ? views.get(activeId) : undefined;
  const selected = snapshot.chats.find((c) => c.key === selectedKey);
  const info = view?.info;
  for (const [id, terminal] of views) terminal.pane.hidden = id !== activeId;
  empty.hidden = !!view;
  el("workspace-title").textContent =
    info?.title ?? selected?.title ?? "Your coding conversations";
  el("workspace-project").textContent = info
    ? `${agentName(info.agent)} · ${info.project}`
    : (selected?.project ?? "Claude Code & Pi · local sessions");
  el("stop-terminal").hidden = !info?.running;
  el("close-terminal").hidden = !info || info.running;
  el("open-selected").hidden = !selected;
  el("empty-title").textContent = selected
    ? "Ready when you are"
    : "Choose a conversation";
  el("empty-description").textContent = selected
    ? "Open this saved conversation to start its agent. Nothing was launched automatically."
    : "Open Claude Code or Pi in a real terminal, right here. Switching chats keeps your agents running.";
  if (view)
    requestAnimationFrame(() => {
      fit(view);
    });
}

async function refresh() {
  if (refreshing) return;
  refreshing = true;
  el<HTMLButtonElement>("refresh").disabled = true;
  try {
    snapshot = await invoke<Overview>("overview");
    for (const info of snapshot.terminals) {
      const view = views.get(info.id);
      if (view) view.info = info;
    }
    renderLists();
    renderWorkspace();
    if (snapshot.warnings.length)
      notice(
        `Some sessions could not be read: ${snapshot.warnings.slice(0, 3).join(" · ")}${snapshot.warnings.length > 3 ? ` · ${snapshot.warnings.length} warnings total` : ""}`,
        true,
      );
  } catch (error) {
    notice(String(error), true);
  } finally {
    refreshing = false;
    el<HTMLButtonElement>("refresh").disabled = false;
  }
}

function fit(view: View) {
  if (
    view.disposed ||
    view.pane.hidden ||
    !view.pane.clientWidth ||
    !view.pane.clientHeight
  )
    return;
  view.fit.fit();
}

function createView(token: string): View {
  const pane = document.createElement("div");
  pane.className = "terminal-pane";
  pane.setAttribute("aria-label", "Coding agent terminal");
  area.append(pane);
  empty.hidden = true;
  const terminal = new Terminal({
    fontFamily: '"SFMono-Regular", Consolas, "Liberation Mono", monospace',
    fontSize: 13,
    cursorBlink: true,
    scrollback: 5000,
    screenReaderMode: true,
    theme: {
      background: "#151718",
      foreground: "#e4e6df",
      cursor: "#d2e59b",
      selectionBackground: "#44503a",
    },
  });
  const addon = new FitAddon();
  terminal.loadAddon(addon);
  terminal.open(pane);
  let resolve!: View["resolve"];
  let reject!: View["reject"];
  const ready = new Promise<TerminalInfo>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  // Failed launches can dispose a terminal before any input/output awaited readiness.
  void ready.catch(() => {});
  const view: View = {
    info: null,
    pane,
    terminal,
    fit: addon,
    channel: new Channel<TerminalEvent>(),
    ready,
    resolve,
    reject,
    token,
    disposed: false,
    reports: Promise.resolve(),
    input: Promise.resolve(),
    inputQueued: 0,
    observer: new ResizeObserver(() => fit(view)),
  };
  view.channel.onmessage = (event) => {
    if (view.disposed) return;
    if (event.type === "data") {
      terminal.write(new Uint8Array(event.data), () => {
        void ready
          .then((info) =>
            invoke("terminal_ack", { id: info.id, sequence: event.sequence }),
          )
          .catch((error) => {
            if (!view.disposed) notice(String(error), true);
          });
      });
    } else if (event.type === "exit") {
      void ready
        .then((info) => {
          info.running = false;
          terminal.writeln(
            `\r\n\x1b[90m[Agent exited${event.code === null ? "" : ` · code ${event.code}`} ]\x1b[0m`,
          );
          void refresh();
        })
        .catch(() => {});
    } else notice(`Terminal: ${event.message}`, true);
  };
  terminal.onData((text) => {
    const bytes = new TextEncoder().encode(text);
    if (view.inputQueued + bytes.length > 1024 * 1024) {
      notice("Paste too large: at most 1 MiB of queued terminal input.", true);
      return;
    }
    view.inputQueued += bytes.length;
    view.input = view.input
      .then(async () => {
        const info = await ready;
        for (let i = 0; i < bytes.length; i += 8192)
          await invoke("terminal_input", {
            id: info.id,
            data: Array.from(bytes.subarray(i, i + 8192)),
          });
      })
      .catch((error) => {
        if (!view.disposed) notice(String(error), true);
      })
      .finally(() => {
        view.inputQueued -= bytes.length;
      });
  });
  terminal.onResize(({ rows, cols }) => {
    if (view.info && rows >= 2 && cols >= 2)
      void invoke("terminal_resize", {
        id: view.info.id,
        rows: Math.min(rows, 1000),
        cols: Math.min(cols, 1000),
      }).catch((error) => notice(String(error), true));
  });
  terminal.parser.registerOscHandler(7577, (payload) => {
    view.reports = view.reports
      .then(async () => {
        const report = await piResumeReport(payload, token);
        if (!report || view.disposed) return;
        const info = await ready;
        if (info.agent !== "pi") return;
        const chat = await invoke<Chat | null>("bind_pi_session", {
          id: info.id,
          sessionId: report.sessionId,
          project: report.project,
        });
        info.chatKey = chat?.key ?? null;
        info.sessionId = chat?.sessionId ?? null;
        if (chat) {
          info.title = chat.title;
          info.project = chat.project;
        }
        if (activeId === info.id) remember(info.chatKey);
        void refresh();
      })
      .catch((error) => notice(`Pi session metadata: ${String(error)}`, true));
    return true;
  });
  view.observer.observe(pane);
  fit(view);
  return view;
}

function dispose(view: View) {
  view.disposed = true;
  view.observer.disconnect();
  view.terminal.dispose();
  view.pane.remove();
}

async function activate(info: TerminalInfo) {
  let view = views.get(info.id);
  if (!view) {
    view = createView(info.resumeToken);
    view.info = info;
    view.resolve(info);
    views.set(info.id, view);
    await invoke("terminal_attach", { id: info.id, output: view.channel });
    // Webview reload does not retain xterm scrollback; a size change requests a native TUI redraw.
    if (info.running) {
      await invoke("terminal_resize", {
        id: info.id,
        rows: view.terminal.rows,
        cols: Math.min(view.terminal.cols + 1, 1000),
      });
      await invoke("terminal_resize", {
        id: info.id,
        rows: view.terminal.rows,
        cols: view.terminal.cols,
      });
    }
  }
  activeId = info.id;
  remember(info.chatKey);
  renderLists();
  renderWorkspace();
  view.terminal.focus();
}

async function launch(chat: Chat | null, profileId?: string, project?: string) {
  if (opening || quitting) return;
  if (chat) {
    const existing = snapshot.terminals.find(
      (t) => t.running && t.chatKey === chat.key,
    );
    if (existing) {
      await activate(existing);
      return;
    }
  }
  opening = true;
  el<HTMLButtonElement>("new-chat").disabled = true;
  notice("Opening agent…");
  const previous = activeId;
  for (const view of views.values()) view.pane.hidden = true;
  const view = createView(crypto.randomUUID());
  try {
    const result = await invoke<OpenResult>("open_terminal", {
      request: {
        key: chat?.key ?? null,
        profileId: profileId ?? null,
        project: project ?? null,
        rows: Math.max(2, view.terminal.rows),
        cols: Math.max(2, view.terminal.cols),
        resumeToken: view.token,
      },
      output: view.channel,
    });
    if (!result.terminal) {
      view.reject(new Error("External session conflict"));
      dispose(view);
      activeId = previous;
      renderWorkspace();
      notice("");
      if (chat) showConflict(chat, result.conflicts);
      return;
    }
    const info = result.terminal;
    const existing = views.get(info.id);
    if (existing || info.resumeToken !== view.token) {
      view.reject(new Error("Terminal already open"));
      dispose(view);
      await activate(info);
    } else {
      view.info = info;
      view.resolve(info);
      views.set(info.id, view);
      activeId = info.id;
      remember(info.chatKey);
      snapshot.terminals.push(info);
      renderLists();
      renderWorkspace();
      view.terminal.focus();
    }
    notice("");
  } catch (error) {
    view.reject(error);
    dispose(view);
    activeId = previous;
    renderWorkspace();
    notice(String(error), true);
  } finally {
    opening = false;
    el<HTMLButtonElement>("new-chat").disabled = false;
  }
}

async function openChat(chat: Chat) {
  remember(chat.key);
  try {
    await launch(chat);
  } catch (error) {
    notice(String(error), true);
  }
}

function showConflict(chat: Chat, conflicts: Conflict[]) {
  pendingConflict = { chat, conflicts };
  const verified = conflicts.find((c) => c.verified);
  el("conflict-description").textContent = verified
    ? `Verified running owner found (PID ${verified.pid}). Stop that agent before resuming here. Other unverified sessions may still require manual close.`
    : `Another ${agentName(chat.agent)} process may be using this project (PID ${conflicts.map((c) => c.pid).join(", ")}). Current conversation ownership cannot be verified. Close the original agent manually, then retry. Matching project folders alone are not proof.`;
  el("take-over").hidden = !verified;
  conflictDialog.showModal();
}

function formMessage(id: string, message = "") {
  const node = el(id);
  node.textContent = message;
  node.hidden = !message;
}

function renderProfileChoices(
  preferred = el<HTMLSelectElement>("profile").value,
) {
  const select = el<HTMLSelectElement>("profile");
  select.replaceChildren(
    ...profiles.map((profile) => {
      const option = new Option(
        `${profile.name} · ${agentName(profile.agent)}`,
        profile.id,
      );
      option.disabled =
        profile.agent === "claude"
          ? !snapshot.claudeAvailable
          : !snapshot.piAvailable;
      if (option.disabled) option.textContent += " (not installed)";
      return option;
    }),
  );
  const available = [...select.options].filter((option) => !option.disabled);
  select.value =
    available.find((option) => option.value === preferred)?.value ??
    available[0]?.value ??
    "";
  el<HTMLButtonElement>("start-chat").disabled = !available.length;
  formMessage(
    "new-error",
    available.length
      ? ""
      : "No available profiles. Create a profile for an installed agent.",
  );
}

el("new-chat").addEventListener("click", async () => {
  const selected = snapshot.chats.find((c) => c.key === selectedKey);
  el<HTMLInputElement>("project").value = selected?.project ?? "";
  el<HTMLButtonElement>("start-chat").disabled = true;
  formMessage("new-error");
  newDialog.showModal();
  try {
    profiles = await invoke<Profile[]>("list_profiles");
    renderProfileChoices();
  } catch (error) {
    formMessage("new-error", String(error));
  }
});
el("cancel-new").addEventListener("click", () => newDialog.close());
el("new-form").addEventListener("submit", (event) => {
  event.preventDefault();
  const profileId = el<HTMLSelectElement>("profile").value;
  if (!profileId) return;
  const project = el<HTMLInputElement>("project").value.trim();
  newDialog.close();
  void launch(null, profileId, project).catch((error) =>
    notice(String(error), true),
  );
});

function editProfile() {
  const profile = profiles.find(
    (p) => p.id === el<HTMLSelectElement>("edit-profile").value,
  );
  el<HTMLInputElement>("profile-name").value = profile?.name ?? "";
  el<HTMLSelectElement>("profile-agent").value = profile?.agent ?? "claude";
  el<HTMLTextAreaElement>("profile-arguments").value = profile?.arguments ?? "";
  el<HTMLButtonElement>("delete-profile").disabled = !profile;
  formMessage("profile-error");
  formMessage("profile-status");
}

function renderProfileEditor(id: string) {
  const select = el<HTMLSelectElement>("edit-profile");
  select.replaceChildren(
    new Option("New profile…", ""),
    ...profiles.map((p) => new Option(p.name, p.id)),
  );
  select.value = id;
  editProfile();
}

async function openProfiles(fromNewChat: boolean) {
  returnToNewChat = fromNewChat;
  if (newDialog.open) newDialog.close();
  el<HTMLFieldSetElement>("profile-fields").disabled = true;
  profilesDialog.showModal();
  try {
    profiles = await invoke<Profile[]>("list_profiles");
    renderProfileEditor(
      fromNewChat ? el<HTMLSelectElement>("profile").value : "",
    );
    el<HTMLFieldSetElement>("profile-fields").disabled = false;
    el<HTMLInputElement>("profile-name").focus();
  } catch (error) {
    profilesDialog.close();
    notice(String(error), true);
  }
}

el("manage-profiles").addEventListener("click", () => void openProfiles(false));
el("edit-profiles").addEventListener("click", () => void openProfiles(true));
el("edit-profile").addEventListener("change", editProfile);
el("close-profiles").addEventListener("click", () => profilesDialog.close());
profilesDialog.addEventListener("cancel", (event) => {
  if (savingProfile) event.preventDefault();
});
profilesDialog.addEventListener("close", () => {
  if (returnToNewChat && !quitting && !quitDialog.open) {
    renderProfileChoices(el<HTMLSelectElement>("edit-profile").value);
    newDialog.showModal();
  }
  returnToNewChat = false;
});
el("profile-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (savingProfile) return;
  savingProfile = true;
  const id = el<HTMLSelectElement>("edit-profile").value || crypto.randomUUID();
  const profile: Profile = {
    id,
    name: el<HTMLInputElement>("profile-name").value.trim(),
    agent: el<HTMLSelectElement>("profile-agent").value as Agent,
    arguments: el<HTMLTextAreaElement>("profile-arguments").value,
  };
  el<HTMLFieldSetElement>("profile-fields").disabled = true;
  formMessage("profile-error");
  formMessage("profile-status");
  try {
    profiles = await invoke<Profile[]>("save_profile", { profile });
    renderProfileEditor(id);
    formMessage(
      "profile-status",
      "Profile saved. Existing chats keep their original arguments.",
    );
  } catch (error) {
    formMessage("profile-error", String(error));
  } finally {
    savingProfile = false;
    el<HTMLFieldSetElement>("profile-fields").disabled = false;
  }
});
el("delete-profile").addEventListener("click", () => {
  formMessage("delete-profile-error");
  deleteProfileDialog.showModal();
});
el("cancel-delete-profile").addEventListener("click", () =>
  deleteProfileDialog.close(),
);
deleteProfileDialog.addEventListener("cancel", (event) => {
  if (savingProfile) event.preventDefault();
});
el("confirm-delete-profile").addEventListener("click", async () => {
  if (savingProfile) return;
  savingProfile = true;
  const confirm = el<HTMLButtonElement>("confirm-delete-profile");
  const cancel = el<HTMLButtonElement>("cancel-delete-profile");
  confirm.disabled = cancel.disabled = true;
  try {
    profiles = await invoke<Profile[]>("delete_profile", {
      id: el<HTMLSelectElement>("edit-profile").value,
    });
    renderProfileEditor("");
    deleteProfileDialog.close();
    formMessage(
      "profile-status",
      "Profile deleted. Existing chats keep their original arguments.",
    );
  } catch (error) {
    formMessage("delete-profile-error", String(error));
  } finally {
    savingProfile = false;
    confirm.disabled = cancel.disabled = false;
  }
});
el("cancel-conflict").addEventListener("click", () => conflictDialog.close());
el("retry-open").addEventListener("click", () => {
  conflictDialog.close();
  if (pendingConflict) void openChat(pendingConflict.chat);
});
el("take-over").addEventListener("click", async () => {
  const conflict = pendingConflict?.conflicts.find((c) => c.verified);
  if (!pendingConflict || !conflict) return;
  const chat = pendingConflict.chat;
  const node = el<HTMLButtonElement>("take-over");
  node.disabled = true;
  try {
    notice("Requesting shutdown of verified external agent…");
    await invoke("take_over", {
      key: chat.key,
      pid: conflict.pid,
      started: conflict.started,
    });
    conflictDialog.close();
    await openChat(chat);
  } catch (error) {
    notice(String(error), true);
  } finally {
    node.disabled = false;
  }
});
el("open-selected").addEventListener("click", () => {
  const chat = snapshot.chats.find((c) => c.key === selectedKey);
  if (chat) void openChat(chat);
});
el("stop-terminal").addEventListener("click", async () => {
  if (!activeId) return;
  const button = el<HTMLButtonElement>("stop-terminal");
  button.disabled = true;
  try {
    await invoke("terminal_stop", { id: activeId });
    notice(
      "Shutdown requested. If agent stays running, exit it inside its terminal; no force-kill is sent.",
    );
  } catch (error) {
    notice(String(error), true);
  } finally {
    button.disabled = false;
    void refresh();
  }
});
el("close-terminal").addEventListener("click", async () => {
  if (!activeId) return;
  const id = activeId;
  try {
    await invoke("terminal_forget", { id });
    const view = views.get(id);
    if (view) dispose(view);
    views.delete(id);
    activeId = null;
    await refresh();
  } catch (error) {
    notice(String(error), true);
  }
});
function requestQuit() {
  if (quitting || quitDialog.open) return;
  returnToNewChat = false;
  if (newDialog.open) newDialog.close();
  if (deleteProfileDialog.open) deleteProfileDialog.close();
  if (profilesDialog.open) profilesDialog.close();
  if (conflictDialog.open) conflictDialog.close();
  quitDialog.showModal();
}
el("cancel-quit").addEventListener("click", () => quitDialog.close());
el("confirm-quit").addEventListener("click", async () => {
  if (quitting) return;
  quitting = true;
  el<HTMLButtonElement>("confirm-quit").disabled = true;
  el<HTMLButtonElement>("cancel-quit").disabled = true;
  try {
    await invoke("quit_app");
  } catch (error) {
    quitDialog.close();
    notice(String(error), true);
  } finally {
    quitting = false;
    el<HTMLButtonElement>("confirm-quit").disabled = false;
    el<HTMLButtonElement>("cancel-quit").disabled = false;
    void refresh();
  }
});
quitDialog.addEventListener("cancel", (event) => {
  if (quitting) event.preventDefault();
});
search.addEventListener("input", renderLists);
el("refresh").addEventListener("click", () => {
  notice("");
  void refresh();
});
document.addEventListener("keydown", (event) => {
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
    event.preventDefault();
    search.focus();
  }
});

if (!("__TAURI_INTERNALS__" in window)) {
  notice(
    "Open the desktop app with npm run desktop. Browser preview cannot discover sessions or start terminals.",
    true,
  );
  el<HTMLButtonElement>("new-chat").disabled = true;
  el<HTMLButtonElement>("manage-profiles").disabled = true;
  el<HTMLButtonElement>("refresh").disabled = true;
  chatList.replaceChildren();
} else {
  void listen("quit-requested", requestQuit).catch((error) =>
    notice(String(error), true),
  );
  void refresh();
  window.setInterval(() => {
    if (!opening && !quitting) void refresh();
  }, 5000);
}
