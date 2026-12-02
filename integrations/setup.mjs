import {
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { randomUUID } from "node:crypto";

const events = [
  "SessionStart",
  "SessionEnd",
  "UserPromptSubmit",
  "PreToolUse",
  "PostToolUse",
  "PostToolUseFailure",
  "PermissionRequest",
  "Notification",
  "Stop",
  "StopFailure",
  "PreCompact",
  "Elicitation",
  "ElicitationResult",
];
export const shellQuote = (value) => `'${value.replaceAll("'", "'\\''")}'`;

export function configure(settings, command, script, install) {
  if (!settings || typeof settings !== "object" || Array.isArray(settings))
    throw new Error("Claude settings must be an object");
  const result = structuredClone(settings);
  if (!install && result.hooks == null) return result;
  result.hooks ??= {};
  if (typeof result.hooks !== "object" || Array.isArray(result.hooks))
    throw new Error("Claude hooks must be an object");
  for (const event of events) {
    const groups = result.hooks[event] ?? [];
    if (!Array.isArray(groups))
      throw new Error(`Invalid Claude hook groups: ${event}`);
    result.hooks[event] = groups.flatMap((group) => {
      if (!Array.isArray(group.hooks))
        throw new Error(`Invalid Claude hook handlers: ${event}`);
      const remaining = group.hooks.filter(
        (hook) =>
          !(
            hook.type === "command" &&
            hook.command?.endsWith(shellQuote(script))
          ),
      );
      return remaining.length === group.hooks.length
        ? [group]
        : remaining.length
          ? [{ ...group, hooks: remaining }]
          : [];
    });
    if (install)
      result.hooks[event].push({
        hooks: [{ type: "command", command, timeout: 3 }],
      });
    if (!result.hooks[event].length) delete result.hooks[event];
  }
  return result;
}

function atomicWrite(file, contents) {
  mkdirSync(dirname(file), { recursive: true, mode: 0o700 });
  const temporary = `${file}.${randomUUID()}.tmp`;
  try {
    writeFileSync(temporary, contents, { flag: "wx", mode: 0o600 });
    renameSync(temporary, file);
  } finally {
    if (existsSync(temporary)) unlinkSync(temporary);
  }
}

export function setup(mode, home = homedir()) {
  if (!["install", "uninstall"].includes(mode))
    throw new Error("Usage: node integrations/setup.mjs install|uninstall");
  const install = mode === "install";
  const destination = join(home, ".pompom", "integrations");
  const script = join(destination, "claude-hook.mjs");
  const command = `${shellQuote(process.execPath)} ${shellQuote(script)}`;
  const settingsFile = join(home, ".claude", "settings.json");
  const original = existsSync(settingsFile)
    ? readFileSync(settingsFile, "utf8")
    : "{}";
  const settings = configure(JSON.parse(original), command, script, install);
  const wrapper = join(home, ".pi", "agent", "extensions", "pompom.js");
  const wrapperSource = `export { default } from ${JSON.stringify(pathToFileURL(join(destination, "pi-extension.mjs")).href)};\n`;
  if (existsSync(wrapper) && readFileSync(wrapper, "utf8") !== wrapperSource)
    throw new Error(`Refusing to overwrite unrelated extension: ${wrapper}`);

  if (install) {
    mkdirSync(destination, { recursive: true, mode: 0o700 });
    for (const name of [
      "reporter.mjs",
      "claude-hook.mjs",
      "pi-extension.mjs",
    ]) {
      atomicWrite(
        join(destination, name),
        readFileSync(new URL(name, import.meta.url), "utf8"),
      );
    }
    atomicWrite(wrapper, wrapperSource);
  }
  if (JSON.stringify(JSON.parse(original)) !== JSON.stringify(settings)) {
    if (existsSync(settingsFile)) {
      const backup = `${settingsFile}.pompom-${randomUUID()}.bak`;
      atomicWrite(backup, original);
      console.log(`Claude settings backup: ${backup}`);
    }
    atomicWrite(settingsFile, `${JSON.stringify(settings, null, 2)}\n`);
  }
  if (!install && existsSync(wrapper)) unlinkSync(wrapper);
  console.log(
    install
      ? "Hooks installed. Run /reload in Pi; restart Claude Code sessions."
      : "Hooks removed. Run /reload in Pi; restart Claude Code. Local metadata kept in ~/.pompom.",
  );
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    setup(process.argv[2]);
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
