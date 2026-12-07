import assert from "node:assert/strict";
import { test } from "node:test";
import { groupChats, projectName, type Chat } from "./model.ts";

const chat = (key: string, project: string, modified: number): Chat => ({
  key,
  project,
  modified,
  title: `Title ${key}`,
  agent: "pi",
  sessionId: key,
  path: `${project}/${key}.jsonl`,
});

test("groups projects and chats by recent activity without mutating input", () => {
  const chats = [
    chat("old", "/one", 1),
    chat("new", "/two", 3),
    chat("middle", "/one", 2),
  ];
  assert.deepEqual(
    groupChats(chats, "").map(([path, chats]) => [
      path,
      chats.map((c) => c.key),
    ]),
    [
      ["/two", ["new"]],
      ["/one", ["middle", "old"]],
    ],
  );
  assert.equal(chats[0].key, "old");
});

test("search only matches titles and project paths, case insensitively", () => {
  const chats = [chat("alpha", "/Project One", 1), chat("beta", "/two", 2)];
  assert.equal(groupChats(chats, " PROJECT ")[0][0], "/Project One");
  assert.equal(groupChats(chats, "ALPHA")[0][1][0].key, "alpha");
  assert.deepEqual(groupChats(chats, "missing"), []);
});

test("project names support Unix and Windows separators", () => {
  assert.equal(projectName("/Users/me/project/"), "project");
  assert.equal(projectName("C:\\Users\\me\\project\\"), "project");
  assert.equal(projectName("/"), "/");
});
