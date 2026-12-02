export type Status = "busy" | "waiting" | "unknown";
export type Provider = "claude" | "pi";

export interface Session {
  id: string;
  provider: Provider;
  pid: number;
  cwd: string;
  name: string;
  preview: string;
  status: Status;
  reason: string;
  uptime: string;
  updatedAt: number | null;
}

export function visibleSessions(
  sessions: Session[],
  query: string,
  provider: string,
  status: string,
): Session[] {
  const term = query.trim().toLowerCase();
  const rank = { waiting: 0, busy: 1, unknown: 2 };
  return sessions
    .filter(
      (session) =>
        (provider === "all" || session.provider === provider) &&
        (status === "all" || session.status === status) &&
        `${session.name} ${session.cwd} ${session.preview}`
          .toLowerCase()
          .includes(term),
    )
    .sort(
      (a, b) => rank[a.status] - rank[b.status] || a.id.localeCompare(b.id),
    );
}
