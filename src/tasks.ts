import { invoke } from "@tauri-apps/api/core";
import {
  scheduleFromInputs,
  scheduleLabel,
  type Schedule,
} from "./task-schedule.ts";
import type { Provider } from "./sessions.ts";

interface Task {
  id: string;
  name: string;
  provider: Provider;
  cwd: string;
  prompt: string;
  schedule: Schedule;
  enabled: boolean;
  nextRun: string | null;
  lastRun: {
    status: "running" | "succeeded" | "failed" | "cancelled" | "interrupted";
    startedAt: string;
    finishedAt: string | null;
    exitCode: number | null;
    output: string;
  } | null;
}
interface Snapshot {
  tasks: Task[];
  error: string | null;
  claudeAvailable: boolean;
  piAvailable: boolean;
  timezone: string;
}
function element<T extends HTMLElement>(id: string): T {
  return document.getElementById(id) as T;
}
const form = element<HTMLFormElement>("task-form");
const dialog = element<HTMLDialogElement>("task-dialog");
const deleteDialog = element<HTMLDialogElement>("delete-task-dialog");
const template = element<HTMLTemplateElement>("task-template");
const cards = new Map<string, HTMLElement>();
let snapshot: Snapshot | null = null;
let refreshPromise: Promise<void> | null = null;
let mutating = false;
let available = false;
let commandError = "";
let pendingDelete: string | null = null;

function showError(message: string) {
  element("task-error").textContent = message;
  element("task-error").hidden = !message;
}
function formatTime(value: string) {
  return new Date(value).toLocaleString([], {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}
function render() {
  element<HTMLButtonElement>("add-task").disabled = !available || mutating;
  element("task-count").textContent =
    available && snapshot ? String(snapshot.tasks.length) : "—";
  element("tasks-empty").hidden =
    !available || !snapshot || snapshot.tasks.length > 0;
  if (!snapshot) return;
  element("task-timezone").textContent =
    `Mac local time (${snapshot.timezone}). Runs only while Pompom is open; missed times are skipped. No overlapping runs per task.`;
  const missing = [
    !snapshot.claudeAvailable && "Claude Code",
    !snapshot.piAvailable && "Pi",
  ]
    .filter(Boolean)
    .join(" and ");
  element("task-warning").textContent = missing
    ? `${missing} CLI not found. Install/sign in from a terminal, then restart Pompom with the CLI on PATH.`
    : "";
  element("task-warning").hidden = !missing;
  for (const [id, card] of cards) {
    if (!snapshot.tasks.some((task) => task.id === id)) {
      card.remove();
      cards.delete(id);
    }
  }
  for (const task of snapshot.tasks) {
    let card = cards.get(task.id);
    if (!card) {
      card = template.content.firstElementChild!.cloneNode(true) as HTMLElement;
      card.dataset.id = task.id;
      cards.set(task.id, card);
      element("tasks").append(card);
    }
    function text(selector: string, value: string) {
      card!.querySelector(selector)!.textContent = value;
    }
    const running = task.lastRun?.status === "running";
    const label = task.provider === "claude" ? "Claude Code" : "Pi";
    text(
      ".agent-label",
      `${label} · ${scheduleLabel(task.schedule)} · ${task.enabled ? "Enabled" : "Paused"}`,
    );
    text("h3", task.name);
    text(".project", task.cwd);
    text(
      ".task-prompt",
      task.prompt.slice(0, 240) + (task.prompt.length > 240 ? "…" : ""),
    );
    const badge = card.querySelector(".badge")!;
    const state = task.lastRun?.status ?? "ready";
    badge.className = `badge ${running ? "busy" : state}`;
    badge.textContent = state[0].toUpperCase() + state.slice(1);
    text(
      ".task-next",
      task.enabled && task.nextRun
        ? `Next: ${formatTime(task.nextRun)}`
        : "Automatic runs paused",
    );
    text(
      ".task-last",
      task.lastRun
        ? `Last started: ${formatTime(task.lastRun.startedAt)}${task.lastRun.finishedAt ? ` · Finished: ${formatTime(task.lastRun.finishedAt)}` : ""}${task.lastRun.exitCode !== null ? ` · Exit ${task.lastRun.exitCode}` : ""}`
        : "Not run yet",
    );
    text('[data-action="run"]', running ? "Stop" : "Run now");
    text('[data-action="toggle"]', task.enabled ? "Pause" : "Enable");
    for (const button of card.querySelectorAll<HTMLButtonElement>("button")) {
      button.disabled =
        !available ||
        mutating ||
        (running && ["edit", "delete"].includes(button.dataset.action!));
    }
    const log = card.querySelector<HTMLElement>("pre")!;
    const output =
      task.lastRun?.output ||
      (running ? "Waiting for agent output…" : "No output recorded.");
    if (log.textContent !== output) {
      const atBottom = log.scrollTop + log.clientHeight >= log.scrollHeight - 4;
      log.textContent = output;
      if (atBottom) log.scrollTop = log.scrollHeight;
    }
    card.querySelector<HTMLElement>(".task-log")!.hidden = !task.lastRun;
  }
}

export function updateTasks(): Promise<void> {
  if (refreshPromise) return refreshPromise;
  if (mutating) return Promise.resolve();
  refreshPromise = (async () => {
    try {
      snapshot = await invoke<Snapshot>("list_tasks");
      available = true;
      showError(commandError || snapshot.error || "");
      render();
    } catch (error) {
      available = false;
      showError(
        `Task view unavailable; shown task state may be stale. Scheduling may still be active while Pompom is open. ${String(error)}`,
      );
      render();
    } finally {
      refreshPromise = null;
    }
  })();
  return refreshPromise;
}

async function mutate(command: string, args: Record<string, unknown>) {
  mutating = true;
  commandError = "";
  render();
  try {
    await refreshPromise;
    await invoke(command, args);
  } finally {
    mutating = false;
    await updateTasks();
  }
}

function frequencyFields() {
  const kind = element<HTMLSelectElement>("task-frequency").value;
  element("task-interval-fields").hidden = kind !== "interval";
  element<HTMLInputElement>("task-interval").disabled = kind !== "interval";
  element<HTMLInputElement>("task-interval").required = kind === "interval";
  element("task-time-field").hidden = kind === "interval";
  element<HTMLInputElement>("task-time").disabled = kind === "interval";
  element<HTMLInputElement>("task-time").required = kind !== "interval";
  element<HTMLFieldSetElement>("task-days").hidden = kind !== "weekly";
  element<HTMLFieldSetElement>("task-days").disabled = kind !== "weekly";
}
function editTask(task?: Task) {
  form.reset();
  element("task-form-error").hidden = true;
  element("task-dialog-title").textContent = task ? "Edit task" : "New task";
  element<HTMLInputElement>("task-id").value = task?.id ?? "";
  element<HTMLInputElement>("task-name").value = task?.name ?? "";
  element<HTMLSelectElement>("task-provider").value =
    task?.provider ?? (snapshot?.claudeAvailable ? "claude" : "pi");
  element<HTMLInputElement>("task-cwd").value = task?.cwd ?? "";
  element<HTMLTextAreaElement>("task-prompt").value = task?.prompt ?? "";
  element<HTMLInputElement>("task-enabled").checked = task?.enabled ?? false;
  const schedule = task?.schedule;
  element<HTMLSelectElement>("task-frequency").value =
    !schedule || schedule.kind === "interval"
      ? "interval"
      : schedule.days.length === 7
        ? "daily"
        : "weekly";
  if (schedule?.kind === "interval") {
    const hours = schedule.minutes % 60 === 0;
    element<HTMLInputElement>("task-interval").value = String(
      hours ? schedule.minutes / 60 : schedule.minutes,
    );
    element<HTMLSelectElement>("task-unit").value = hours ? "hours" : "minutes";
  } else if (schedule?.kind === "calendar")
    element<HTMLInputElement>("task-time").value = schedule.time;
  for (const checkbox of element(
    "task-days",
  ).querySelectorAll<HTMLInputElement>("input")) {
    checkbox.checked =
      schedule?.kind === "calendar"
        ? schedule.days.includes(Number(checkbox.value))
        : Number(checkbox.value) <= 5;
  }
  frequencyFields();
  dialog.showModal();
  element("task-name").focus();
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (mutating) return;
  const save = element<HTMLButtonElement>("save-task");
  save.disabled = true;
  try {
    const schedule = scheduleFromInputs(
      element<HTMLSelectElement>("task-frequency").value,
      Number(element<HTMLInputElement>("task-interval").value),
      element<HTMLSelectElement>("task-unit").value,
      element<HTMLInputElement>("task-time").value,
      [
        ...element("task-days").querySelectorAll<HTMLInputElement>(
          "input:checked",
        ),
      ].map((checkbox) => Number(checkbox.value)),
    );
    await mutate("save_task", {
      input: {
        id: element<HTMLInputElement>("task-id").value || null,
        name: element<HTMLInputElement>("task-name").value,
        provider: element<HTMLSelectElement>("task-provider").value,
        cwd: element<HTMLInputElement>("task-cwd").value,
        prompt: element<HTMLTextAreaElement>("task-prompt").value,
        schedule,
        enabled: element<HTMLInputElement>("task-enabled").checked,
      },
    });
    dialog.close();
  } catch (error) {
    element("task-form-error").textContent = String(error);
    element("task-form-error").hidden = false;
  } finally {
    save.disabled = false;
  }
});
element("add-task").addEventListener("click", () => editTask());
element("task-frequency").addEventListener("change", frequencyFields);
for (const id of ["close-task", "cancel-task"])
  element(id).addEventListener("click", () => dialog.close());

element("tasks").addEventListener("click", async (event) => {
  const button = (event.target as HTMLElement).closest<HTMLButtonElement>(
    "button[data-action]",
  );
  const task = snapshot?.tasks.find(
    (task) => task.id === button?.closest<HTMLElement>(".task")?.dataset.id,
  );
  if (!button || !task || mutating) return;
  if (button.dataset.action === "edit") {
    editTask(task);
    return;
  }
  if (button.dataset.action === "delete") {
    pendingDelete = task.id;
    element("delete-task-description").textContent = task.name;
    deleteDialog.returnValue = "cancel";
    deleteDialog.showModal();
    return;
  }
  try {
    if (button.dataset.action === "toggle")
      await mutate("set_task_enabled", { id: task.id, enabled: !task.enabled });
    else
      await mutate(
        task.lastRun?.status === "running" ? "stop_task" : "run_task",
        { id: task.id },
      );
  } catch (error) {
    commandError = String(error);
    showError(commandError);
  }
});
deleteDialog.addEventListener("close", async () => {
  const id = pendingDelete;
  pendingDelete = null;
  if (deleteDialog.returnValue !== "delete" || !id) return;
  try {
    await mutate("delete_task", { id });
  } catch (error) {
    commandError = String(error);
    showError(commandError);
  }
});
