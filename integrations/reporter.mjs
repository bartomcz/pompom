import { execFileSync } from "node:child_process";
import {
  mkdirSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { randomUUID } from "node:crypto";

export function shortText(value, limit = 240) {
  return typeof value === "string"
    ? value.replace(/\s+/g, " ").trim().slice(0, limit)
    : "";
}

export function processStart(pid) {
  return execFileSync("/bin/ps", ["-p", String(pid), "-o", "lstart="], {
    encoding: "utf8",
    timeout: 1000,
    env: { ...process.env, LC_ALL: "C" },
  })
    .trim()
    .replace(/\s+/g, " ");
}

export function createReporter(provider, pid = process.pid, home = homedir()) {
  const directory = join(home, ".pompom", "sessions");
  const file = join(directory, `${provider}-${pid}.json`);
  const start = processStart(pid);
  return {
    read(sessionId) {
      try {
        const record = JSON.parse(readFileSync(file, "utf8"));
        if (record.processStart === start && record.sessionId === sessionId)
          return record;
      } catch (error) {
        if (error.code !== "ENOENT")
          console.warn("Pompom: ignoring unreadable session metadata.");
      }
      return {
        name: "",
        preview: "",
        status: "unknown",
        reason: "Awaiting lifecycle event",
      };
    },
    write(record) {
      mkdirSync(directory, { recursive: true, mode: 0o700 });
      const temporary = `${file}.${randomUUID()}.tmp`;
      try {
        writeFileSync(
          temporary,
          JSON.stringify({
            ...record,
            provider,
            pid,
            processStart: start,
            updatedAt: Date.now(),
          }),
          { mode: 0o600, flag: "wx" },
        );
        renameSync(temporary, file);
      } finally {
        try {
          unlinkSync(temporary);
        } catch (error) {
          if (error.code !== "ENOENT") throw error;
        }
      }
    },
    remove() {
      try {
        unlinkSync(file);
      } catch (error) {
        if (error.code !== "ENOENT") throw error;
      }
    },
  };
}
