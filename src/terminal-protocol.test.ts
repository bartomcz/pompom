import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import { piResumeReport } from "./terminal-protocol.ts";

const token = "only-known-to-agent-and-terminal";
const encode = (value: string) => Buffer.from(value).toString("base64");
function sign(body: string) {
  return `${body}:mac=${createHash("sha256").update(`${body}:${token}`).digest("hex")}`;
}
const prefix = () => `pid=42:time=${Math.floor(Date.now() / 1000)}`;

test("accepts authenticated Pi session metadata, not executable commands", async () => {
  const payload = sign(
    `${prefix()}:argv=${["pi", "--session", "full-session-id"].map(encode).join(",")}:cwd=${encode("/project with spaces/日本")}`,
  );
  assert.deepEqual(await piResumeReport(payload, token), {
    sessionId: "full-session-id",
    project: "/project with spaces/日本",
  });
  assert.equal(await piResumeReport(payload, "wrong-token"), null);
  assert.equal(
    await piResumeReport(payload.replace("pid=42", "pid=43"), token),
    null,
  );
});

test("rejects stale, oversized and malformed reports; accepts clear", async () => {
  assert.equal(
    await piResumeReport(sign("pid=42:time=1:clear=1"), token),
    null,
  );
  assert.equal(await piResumeReport("x".repeat(5000), token), null);
  assert.equal(
    await piResumeReport(sign(`${prefix()}:argv=!:cwd=!`), token),
    null,
  );
  assert.deepEqual(await piResumeReport(sign(`${prefix()}:clear=1`), token), {
    sessionId: null,
    project: null,
  });
});
