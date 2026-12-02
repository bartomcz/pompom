import { invoke } from "@tauri-apps/api/core";
import { canSend, needsHandoff, statusLabel, type ChatDetail, type ChatSummary } from "./chat-model.ts";

interface Snapshot { chats: ChatSummary[]; error: string | null; claudeAvailable: boolean; piAvailable: boolean }
function element<T extends HTMLElement>(id: string): T { return document.getElementById(id) as T; }
const newDialog = element<HTMLDialogElement>("new-chat-dialog");
const newForm = element<HTMLFormElement>("new-chat-form");
const deleteDialog = element<HTMLDialogElement>("delete-chat-dialog");
const prompt = element<HTMLTextAreaElement>("chat-prompt");
const drafts = new Map<string, string>();
const buttons = new Map<string, HTMLButtonElement>();
let snapshot: Snapshot | null = null;
let activeId: string | null = null;
let current: ChatDetail | null = null;
let available = false;
let pending = false;
let errorText = "";
let refreshing: Promise<void> | null = null;
let detailVersion = 0;
let transcriptKey = "";
let deleteId: string | null = null;

function showError(message: string) {
  errorText = message;
  element("chat-service-error").textContent = message;
  element("chat-service-error").hidden = !message;
}
function render() {
  element<HTMLButtonElement>("new-chat").disabled = !available || pending;
  element("chat-count").textContent = available && snapshot ? String(snapshot.chats.length) : "—";
  element("chats-empty").hidden = !available || !snapshot || snapshot.chats.length > 0;
  element("chat-layout").hidden = !snapshot?.chats.length;
  if (snapshot) {
    const missing = [!snapshot.claudeAvailable && "Claude Code", !snapshot.piAvailable && "Pi"].filter(Boolean).join(" and ");
    element("chat-warning").textContent = missing ? `${missing} CLI not found. Install/sign in from a terminal and restart Pompom with the CLI on PATH.` : "";
    element("chat-warning").hidden = !missing;
    for (const [id, button] of buttons) {
      if (!snapshot.chats.some((chat) => chat.id === id)) { button.remove(); buttons.delete(id); drafts.delete(id); }
    }
    for (const chat of snapshot.chats) {
      let button = buttons.get(chat.id);
      if (!button) {
        button = document.createElement("button");
        button.type = "button";
        button.className = "chat-choice";
        const name = document.createElement("strong");
        const status = document.createElement("span");
        button.append(name, status);
        button.addEventListener("click", () => void selectChat(chat.id));
        buttons.set(chat.id, button);
        element("chat-list").append(button);
      }
      button.querySelector("strong")!.textContent = chat.name;
      button.querySelector("span")!.textContent = `${chat.provider === "claude" ? "Claude Code" : "Pi"} · ${statusLabel(chat.status)}`;
      button.setAttribute("aria-current", String(chat.id === activeId));
      button.disabled = pending;
    }
  }
  element("chat-pane").hidden = !current || current.id !== activeId;
  if (!current || current.id !== activeId) return;
  const running = current.status === "running";
  const handoff = needsHandoff(current.status);
  element("chat-title").textContent = current.name;
  element("chat-project").textContent = `${current.provider === "claude" ? "Claude Code" : "Pi"} · ${current.cwd}`;
  element("chat-status").textContent = statusLabel(current.status);
  element("chat-status").className = `badge ${running ? "busy" : current.status}`;
  element<HTMLButtonElement>("chat-stop").disabled = pending || !running;
  element<HTMLButtonElement>("chat-terminal").disabled = !available || pending || running || !current.resumeCommand || handoff;
  element<HTMLButtonElement>("chat-delete").disabled = !available || pending || running;
  element("chat-turn-error").textContent = current.error ?? "";
  element("chat-turn-error").hidden = !current.error;
  element("chat-truncated").hidden = !current.historyTruncated;
  element("chat-busy").hidden = !running;
  element("chat-handoff").hidden = !handoff;
  element("chat-compose").hidden = handoff;
  element<HTMLButtonElement>("chat-send").disabled = !canSend(current, available, pending);
  element("chat-handoff-help").textContent = current.status === "awaitingTerminal" ? "Exit the original terminal agent (not just the chat turn), then take control below. Pompom will not kill it or start a model call during handoff." : "Pompom has released this conversation. Run the command below in your terminal. Exit that agent before taking control here again. Never use two controllers for the same session.";
  element("chat-command-box").hidden = current.status !== "terminal" || !current.resumeCommand;
  element<HTMLTextAreaElement>("chat-command").value = current.resumeCommand ?? "";
  element<HTMLButtonElement>("chat-take-control").disabled = !available || pending;
  const key = JSON.stringify([current.id, current.messages]);
  if (key !== transcriptKey) {
    const container = element("chat-messages");
    const atBottom = container.scrollTop + container.clientHeight >= container.scrollHeight - 24;
    const changedChat = !transcriptKey || !transcriptKey.startsWith(`["${current.id}"`);
    const nodes = current.messages.map((message) => {
      const article = document.createElement("article");
      article.className = `chat-message ${message.role}`;
      const label = document.createElement("strong");
      label.textContent = message.role === "user" ? "You" : current!.provider === "claude" ? "Claude Code" : "Pi";
      const body = document.createElement("div");
      body.className = "chat-message-body";
      body.textContent = message.text;
      article.append(label, body);
      return article;
    });
    if (!nodes.length) {
      const empty = document.createElement("p");
      empty.className = "task-help";
      empty.textContent = handoff ? "Transcript will load after the terminal agent exits and you take control." : "Send a message to start this conversation. No model call has been made yet.";
      container.replaceChildren(empty);
    } else container.replaceChildren(...nodes);
    if (atBottom || changedChat) container.scrollTop = container.scrollHeight;
    transcriptKey = key;
  }
}

async function loadDetail(id: string) {
  const version = ++detailVersion;
  try {
    const detail = await invoke<ChatDetail>("get_chat", { id });
    if (activeId !== id || version !== detailVersion) return;
    current = detail;
    render();
  } catch (error) {
    if (activeId === id && version === detailVersion) {
      available = false;
      showError(`Could not load chat; a turn may still be running. ${String(error)}`);
      render();
    }
  }
}
async function selectChat(id: string) {
  if (pending) return;
  if (activeId) drafts.set(activeId, prompt.value);
  activeId = id;
  prompt.value = drafts.get(id) ?? "";
  element<HTMLInputElement>("chat-control-trusted").checked = false;
  render();
  await loadDetail(id);
}

export function updateChats(): Promise<void> {
  if (refreshing) return refreshing;
  if (pending) return Promise.resolve();
  refreshing = (async () => {
    try {
      snapshot = await invoke<Snapshot>("list_chats");
      available = true;
      showError(errorText || snapshot.error || "");
      if (!snapshot.chats.some((chat) => chat.id === activeId)) {
        activeId = snapshot.chats.at(-1)?.id ?? null;
        current = null;
        prompt.value = activeId ? drafts.get(activeId) ?? "" : "";
      }
      render();
      if (activeId) await loadDetail(activeId);
    } catch (error) {
      available = false;
      showError(`Chat view unavailable; current turn may still be running. ${String(error)}`);
      render();
    } finally { refreshing = null; }
  })();
  return refreshing;
}
async function mutate<T>(command: string, args: Record<string, unknown>): Promise<T> {
  pending = true;
  showError("");
  render();
  try { await refreshing; return await invoke<T>(command, args); }
  finally { pending = false; await updateChats(); }
}

export async function continueInPompom(sessionKey: string) {
  try {
    const id = await mutate<string>("import_chat", { sessionKey });
    await selectChat(id);
  } catch (error) { showError(String(error)); }
  element("chat-section").scrollIntoView({ behavior: "smooth", block: "start" });
}

element("new-chat").addEventListener("click", () => {
  newForm.reset();
  element("new-chat-error").hidden = true;
  element<HTMLSelectElement>("new-chat-provider").value = snapshot?.claudeAvailable ? "claude" : "pi";
  newDialog.showModal();
  element("new-chat-name").focus();
});
for (const id of ["close-new-chat", "cancel-new-chat"]) element(id).addEventListener("click", () => newDialog.close());
newForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (pending) return;
  const button = element<HTMLButtonElement>("create-chat");
  button.disabled = true;
  try {
    const id = await mutate<string>("create_chat", { input: {
      provider: element<HTMLSelectElement>("new-chat-provider").value,
      name: element<HTMLInputElement>("new-chat-name").value,
      cwd: element<HTMLInputElement>("new-chat-cwd").value,
      trusted: element<HTMLInputElement>("new-chat-trusted").checked,
    }});
    newDialog.close();
    await selectChat(id);
    prompt.focus();
  } catch (error) { element("new-chat-error").textContent = String(error); element("new-chat-error").hidden = false; }
  finally { button.disabled = false; }
});

element("chat-compose").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (!canSend(current, available, pending) || !activeId) return;
  const id = activeId;
  const text = prompt.value;
  try {
    await mutate("send_chat", { id, prompt: text });
    if (activeId === id && prompt.value === text) { prompt.value = ""; drafts.delete(id); }
  } catch (error) { showError(String(error)); }
});
prompt.addEventListener("keydown", (event) => {
  if ((event.ctrlKey || event.metaKey) && event.key === "Enter") { event.preventDefault(); element<HTMLFormElement>("chat-compose").requestSubmit(); }
});
element("chat-stop").addEventListener("click", async () => {
  if (!activeId || pending) return;
  try { await mutate("stop_chat", { id: activeId }); } catch (error) { showError(String(error)); }
});
element("chat-control-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (!activeId || pending) return;
  try { await mutate("control_chat", { id: activeId, trusted: element<HTMLInputElement>("chat-control-trusted").checked }); element<HTMLInputElement>("chat-control-trusted").checked = false; }
  catch (error) { showError(String(error)); }
});
element("chat-terminal").addEventListener("click", async () => {
  if (!activeId || pending) return;
  try { await mutate("terminal_chat", { id: activeId }); element<HTMLInputElement>("chat-control-trusted").checked = false; }
  catch (error) { showError(String(error)); }
});
element("chat-copy-command").addEventListener("click", async () => {
  const command = element<HTMLTextAreaElement>("chat-command");
  try { await navigator.clipboard.writeText(command.value); }
  catch { command.focus(); command.select(); showError("Clipboard unavailable. Command selected; copy it manually."); }
});
element("chat-delete").addEventListener("click", () => {
  if (!current || pending) return;
  deleteId = current.id;
  element("delete-chat-name").textContent = current.name;
  deleteDialog.returnValue = "cancel";
  deleteDialog.showModal();
});
deleteDialog.addEventListener("close", async () => {
  const id = deleteId; deleteId = null;
  if (!id || deleteDialog.returnValue !== "delete") return;
  try { await mutate("delete_chat", { id }); }
  catch (error) { showError(String(error)); }
});
