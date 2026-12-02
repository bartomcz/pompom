import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";
import { findClaudePid, updateClaude } from "./claude-hook.mjs";
import { createReporter, shortText } from "./reporter.mjs";
import { configure, setup, shellQuote } from "./setup.mjs";

function temporary(t) {
  const directory = mkdtempSync(join(tmpdir(), "pompom-test-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
}
const previous = {
  name: "Login",
  preview: "Old text",
  status: "waiting",
  reason: "Ready",
};

test("Claude lifecycle includes permissions, questions, interrupts and completion", () => {
  let state = updateClaude(
    { hook_event_name: "UserPromptSubmit", prompt: "Fix login" },
    previous,
  );
  assert.equal(state.status, "busy");
  assert.equal(state.preview, "Fix login");
  for (const event of ["PermissionRequest", "Elicitation"]) {
    state = updateClaude({ hook_event_name: event }, state);
    assert.equal(state.status, "waiting");
  }
  state = updateClaude(
    { hook_event_name: "PreToolUse", tool_name: "AskUserQuestion" },
    state,
  );
  assert.equal(state.status, "waiting");
  state = updateClaude({ hook_event_name: "PostToolUse" }, state);
  assert.equal(state.status, "busy");
  state = updateClaude(
    { hook_event_name: "PostToolUseFailure", is_interrupt: true },
    state,
  );
  assert.equal(state.status, "waiting");
  state = updateClaude(
    { hook_event_name: "Stop", last_assistant_message: "Fixed it" },
    state,
  );
  assert.equal(state.status, "waiting");
  assert.equal(state.preview, "Fixed it");
  assert.equal(state.name, "Login");
  assert.equal(updateClaude({ hook_event_name: "SessionEnd" }, state), null);
});

test("Claude ignores subagents and unrelated notifications", () => {
  assert.equal(
    updateClaude(
      { hook_event_name: "PreToolUse", agent_id: "child" },
      previous,
    ),
    undefined,
  );
  assert.equal(
    updateClaude(
      { hook_event_name: "Notification", notification_type: "auth_success" },
      previous,
    ),
    undefined,
  );
  assert.equal(
    updateClaude(
      { hook_event_name: "Notification", notification_type: "idle_prompt" },
      previous,
    ).status,
    "waiting",
  );
  assert.equal(
    updateClaude(
      { hook_event_name: "SessionStart", source: "compact" },
      previous,
    ).status,
    "busy",
  );
  assert.equal(
    updateClaude(
      { hook_event_name: "SessionStart", session_title: "Custom title" },
      previous,
    ).name,
    "Custom title",
  );
});

test("Claude PID comes from ancestry, never arbitrary command text", () => {
  const processes =
    "1 0 launchd\n10 1 /opt/bin/claude\n20 10 /bin/sh -c node hook.mjs\n30 20 node hook.mjs\n40 1 bash -c claude\n";
  assert.equal(findClaudePid(processes, 20), 10);
  assert.equal(findClaudePid(processes, 40), undefined);
  assert.equal(findClaudePid("2 3 bash\n3 2 bash", 2), undefined);
});

test("reporter writes private, atomic metadata and rejects reused sessions", (t) => {
  const home = temporary(t);
  const reporter = createReporter("pi", process.pid, home);
  reporter.write({ ...previous, sessionId: "one", cwd: "/project" });
  assert.equal(reporter.read("one").name, "Login");
  assert.equal(reporter.read("two").status, "unknown");
  const directory = join(home, ".pompom", "sessions");
  const file = join(directory, readdirSync(directory)[0]);
  assert.equal(statSync(file).mode & 0o777, 0o600);
  assert.equal(statSync(directory).mode & 0o777, 0o700);
  const record = JSON.parse(readFileSync(file, "utf8"));
  writeFileSync(
    file,
    JSON.stringify({ ...record, processStart: "previous process" }),
  );
  assert.equal(reporter.read("one").status, "unknown");
  assert.equal(shortText("hello\n world"), "hello world");
  assert.equal(shortText("x".repeat(500)).length, 240);
  reporter.remove();
  reporter.remove();
  assert.equal(readdirSync(directory).length, 0);
});

test("setup preserves unrelated hooks, is idempotent and can uninstall", (t) => {
  const home = temporary(t);
  const original = {
    model: "custom",
    hooks: {
      Stop: [
        { matcher: "", hooks: [{ type: "command", command: "echo kept" }] },
      ],
    },
  };
  const script = "/a path/it's/pompom.mjs";
  const command = `'node' ${shellQuote(script)}`;
  const installed = configure(original, command, script, true);
  assert.deepEqual(configure(installed, command, script, true), installed);
  const uninstalled = configure(installed, command, script, false);
  assert.deepEqual(uninstalled, original);
  assert.equal(original.hooks.Stop.length, 1);
  assert.throws(() =>
    configure({ hooks: { Stop: {} } }, command, script, true),
  );
  assert.throws(() => configure([], command, script, true));
  setup("install", home);
  const settings = join(home, ".claude", "settings.json");
  const first = readFileSync(settings, "utf8");
  setup("install", home);
  assert.equal(readFileSync(settings, "utf8"), first);
  setup("uninstall", home);
  assert.equal(
    existsSync(join(home, ".pi", "agent", "extensions", "pompom.js")),
    false,
  );
  assert.deepEqual(JSON.parse(readFileSync(settings, "utf8")).hooks, {});
});

test("uninstall leaves a clean profile untouched", (t) => {
  const home = temporary(t);
  setup("uninstall", home);
  assert.deepEqual(readdirSync(home), []);
});

test("setup refuses malformed settings without changing anything", (t) => {
  const home = temporary(t);
  setup("install", home);
  const settings = join(home, ".claude", "settings.json");
  writeFileSync(settings, "{broken");
  assert.throws(() => setup("install", home));
  assert.equal(readFileSync(settings, "utf8"), "{broken");
});

test("Pi extension reports full lifecycle without treating agent_end as idle", (t) => {
  const home = temporary(t);
  execFileSync(
    process.execPath,
    [
      "--input-type=module",
      "-e",
      `
    import assert from 'node:assert/strict';
    import { readFileSync, existsSync } from 'node:fs';
    import extension from ${JSON.stringify(new URL("./pi-extension.mjs", import.meta.url).href)};
    const handlers = new Map();
    extension({ on: (name, handler) => handlers.set(name, handler) });
    const file = process.env.HOME + '/.pompom/sessions/pi-' + process.pid + '.json';
    let name;
    let branch = [{ type: 'message', message: { role: 'user', content: 'First prompt' } }];
    const ctx = { cwd: '/test/project', isIdle: () => true, sessionManager: {
      getSessionId: () => 'test-session', getSessionName: () => name,
      getBranch: () => branch,
    }};
    const emit = (event, data = {}) => handlers.get(event)?.(data, ctx);
    const state = () => JSON.parse(readFileSync(file, 'utf8'));
    emit('session_start');
    assert.equal(state().status, 'waiting');
    assert.equal(state().name, 'First prompt');
    emit('agent_start'); emit('agent_end');
    assert.equal(state().status, 'busy');
    emit('ui_prompt_start'); assert.equal(state().status, 'waiting');
    emit('ui_prompt_end'); assert.equal(state().status, 'busy');
    emit('message_end', { message: { role: 'assistant', content: [{ type: 'thinking', thinking: 'secret' }, { type: 'text', text: 'Public answer' }] } });
    assert.equal(state().preview, 'Public answer');
    emit('agent_settled'); assert.equal(state().status, 'waiting');
    for (const end of ['session_compact', 'session_compact_failed']) {
      emit('session_before_compact'); assert.equal(state().status, 'busy');
      emit(end); assert.equal(state().status, 'waiting');
    }
    branch = [
      { type: 'message', message: { role: 'user', content: 'Other branch' } },
      { type: 'message', message: { role: 'assistant', content: [{ type: 'toolCall', name: 'read' }] } },
    ];
    emit('session_tree'); assert.equal(state().preview, 'Other branch');
    name = 'Named session'; emit('session_info_changed', { name });
    assert.equal(state().name, name);
    name = undefined; emit('session_info_changed', {});
    assert.equal(state().name, 'Other branch');
    emit('session_shutdown'); assert.equal(existsSync(file), false);
    branch = []; emit('session_start');
    emit('message_end', { message: { role: 'user', content: 'Brand new prompt' } });
    assert.equal(state().name, 'Brand new prompt');
    emit('session_shutdown');
  `,
    ],
    { env: { ...process.env, HOME: home }, stdio: "pipe" },
  );
});

test("Claude hook runs end-to-end under real Claude-named ancestor", (t) => {
  const home = temporary(t);
  const hook = fileURLToPath(new URL("./claude-hook.mjs", import.meta.url));
  execFileSync(
    process.execPath,
    [
      "--input-type=module",
      "-e",
      `
    import assert from 'node:assert/strict';
    import { spawnSync } from 'node:child_process';
    import { readFileSync, existsSync } from 'node:fs';
    process.title = 'claude';
    const file = process.env.HOME + '/.pompom/sessions/claude-' + process.pid + '.json';
    const send = (hook_event_name, extra = {}) => {
      const result = spawnSync(process.execPath, [${JSON.stringify(hook)}], {
        input: JSON.stringify({ session_id: 'test', cwd: '/project', hook_event_name, ...extra }), encoding: 'utf8',
      });
      assert.equal(result.status, 0, result.stderr);
    };
    send('UserPromptSubmit', { prompt: 'Fix login' });
    assert.equal(JSON.parse(readFileSync(file, 'utf8')).status, 'busy');
    send('PermissionRequest'); assert.equal(JSON.parse(readFileSync(file, 'utf8')).status, 'waiting');
    send('Stop', { last_assistant_message: 'Done' });
    assert.equal(JSON.parse(readFileSync(file, 'utf8')).preview, 'Done');
    send('SessionEnd'); assert.equal(existsSync(file), false);
  `,
    ],
    { env: { ...process.env, HOME: home }, stdio: "pipe" },
  );
});
