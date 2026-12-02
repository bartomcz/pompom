import assert from "node:assert/strict";
import { test } from "node:test";
import { visibleSessions, type Session } from "./sessions.ts";

const sessions: Session[] = [
  {
    id: "1",
    provider: "pi",
    status: "busy",
    name: "Login",
    cwd: "/work/api",
    preview: "Fixing tokens",
    pid: 1,
    reason: "Running",
    uptime: "01:00",
    updatedAt: 1,
  },
  {
    id: "2",
    provider: "claude",
    status: "waiting",
    name: "Styles",
    cwd: "/work/web",
    preview: "Choose color",
    pid: 2,
    reason: "Answer needed",
    uptime: "02:00",
    updatedAt: 1,
  },
  {
    id: "3",
    provider: "pi",
    status: "unknown",
    name: "",
    cwd: "/work/docs",
    preview: "",
    pid: 3,
    reason: "Not connected",
    uptime: "03:00",
    updatedAt: null,
  },
];

test("waiting sessions first; original order stays untouched", () => {
  assert.deepEqual(
    visibleSessions(sessions, "", "all", "all").map((session) => session.id),
    ["2", "1", "3"],
  );
  assert.equal(sessions[0].id, "1");
});

test("search matches name, path and preview, with combined filters", () => {
  for (const query of [" LOGIN ", "api", "TOKENS"]) {
    assert.deepEqual(
      visibleSessions(sessions, query, "pi", "busy").map(
        (session) => session.id,
      ),
      ["1"],
    );
  }
  assert.equal(visibleSessions(sessions, "tokens", "claude", "all").length, 0);
  assert.equal(visibleSessions(sessions, "", "all", "unknown").length, 1);
  assert.deepEqual(visibleSessions([], "", "all", "all"), []);
});
