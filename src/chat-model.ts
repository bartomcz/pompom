import type { Provider } from "./sessions.ts";

export type ChatStatus = "ready" | "running" | "failed" | "cancelled" | "interrupted" | "awaitingTerminal" | "terminal";
export interface ChatSummary {
  id: string;
  provider: Provider;
  name: string;
  cwd: string;
  status: ChatStatus;
  updatedAt: string;
}
export interface ChatDetail extends ChatSummary {
  initialized: boolean;
  messages: { id: string; role: "user" | "assistant"; text: string; createdAt: string }[];
  historyTruncated: boolean;
  error: string | null;
  resumeCommand: string | null;
}
export function needsHandoff(status: ChatStatus): boolean {
  return status === "awaitingTerminal" || status === "terminal";
}
export function canSend(chat: ChatDetail | null, available: boolean, pending: boolean): boolean {
  return !!chat && available && !pending && chat.status !== "running" && !needsHandoff(chat.status);
}
export function statusLabel(status: ChatStatus): string {
  return status === "awaitingTerminal" ? "Exit terminal first" : status === "terminal" ? "Terminal control" : status[0].toUpperCase() + status.slice(1);
}
