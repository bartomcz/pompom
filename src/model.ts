export type Agent = "claude" | "pi";

export interface Profile {
  id: string;
  name: string;
  agent: Agent;
  arguments: string;
}

export interface Chat {
  key: string;
  agent: Agent;
  sessionId: string;
  path: string;
  project: string;
  title: string;
  modified: number;
}

export interface TerminalInfo {
  id: string;
  agent: Agent;
  project: string;
  title: string;
  chatKey: string | null;
  sessionId: string | null;
  resumeToken: string;
  running: boolean;
}

export interface Overview {
  chats: Chat[];
  warnings: string[];
  terminals: TerminalInfo[];
  claudeAvailable: boolean;
  piAvailable: boolean;
}

export function agentName(agent: Agent): string {
  return agent === "claude" ? "Claude Code" : "Pi";
}

export function projectName(path: string): string {
  return (
    path
      .replace(/[\\/]+$/, "")
      .split(/[\\/]/)
      .pop() || path
  );
}

export function groupChats(chats: Chat[], query: string): [string, Chat[]][] {
  const groups = new Map<string, Chat[]>();
  const search = query.trim().toLocaleLowerCase();
  for (const chat of [...chats].sort((a, b) => b.modified - a.modified)) {
    if (
      search &&
      !`${chat.title}\n${chat.project}`.toLocaleLowerCase().includes(search)
    )
      continue;
    const group = groups.get(chat.project) ?? [];
    group.push(chat);
    groups.set(chat.project, group);
  }
  return [...groups];
}
