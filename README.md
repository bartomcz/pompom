# Pompom

Local macOS desktop dashboard for running **Claude Code** and **Pi** sessions. Built with Tauri 2, Rust, and vanilla TypeScript. No server, account, telemetry, or cloud sync.

- Running sessions, project paths, PID, and uptime; refreshes every two seconds.
- **Busy** while working; **Waiting** when ready for input or awaiting approval/an answer.
- Session name (or first prompt) and a 240-character latest-message preview.
- Search and filter by agent/status. Waiting sessions come first.
- Unconnected processes show **Unknown**, not a guessed state.
- Saved interval, daily, and weekday prompt schedules, with Run now/Stop and latest-run logs.

## Run

Requires macOS 11+, Node.js 22.18+ (Pi itself requires 22.19+), Rust 1.89+, and Xcode command-line tools. Install Tauri's [macOS prerequisites](https://v2.tauri.app/start/prerequisites/#macos) first.

```sh
npm ci
npm run desktop
```

`npm run dev` alone serves the frontend; session discovery and scheduling require the Tauri desktop window.

## Connect sessions

Process discovery works without configuration. For busy/waiting status and previews, opt into lifecycle integrations:

```sh
npm run hooks:install
```

This command:

1. Copies the integration scripts to `~/.pompom/integrations/` (moving this checkout won't break hooks).
2. Adds a Pi extension at `~/.pi/agent/extensions/pompom.js`.
3. Merges command hooks into `~/.claude/settings.json`, preserving other settings/hooks. An existing settings file gets a private, uniquely named backup before changes.

Run **`/reload` in existing Pi sessions** and **restart Claude Code sessions**. Installation affects the default user profiles only; custom `CLAUDE_CONFIG_DIR` / Pi agent directories need manual wiring to these scripts. Re-run installation after changing Node's installation path or updating these integration scripts.

Uninstall:

```sh
npm run hooks:uninstall
```

Then reload Pi/restart Claude again. Uninstall removes only Pompom hook handlers and its extension wrapper; it leaves local metadata/backups intact. Integration installation is never performed automatically by the app or `npm install`.

## Scheduled prompts

Open **Scheduled tasks → New task**. Choose Claude Code or Pi, an absolute project folder, and a prompt, then choose:

- **Interval:** every N minutes or hours (1 minute to 365 days).
- **Daily:** one local time every day.
- **Weekdays:** one local time on selected days, Monday through Sunday.

New tasks start **paused** unless you check **Enable automatic runs**. Saving requires acknowledging that you trust the prompt/project. Each run starts a **fresh, named, non-interactive CLI session**, using that agent's configured model and credentials. It does not inject prompts into existing interactive sessions. Sign in to the chosen CLI from a terminal first.

### Scheduling behavior

- Scheduler runs in the native backend, independently of frontend refresh. **Only while Pompom is open**; closing its window quits the app. No launchd jobs, background service, or wake-from-sleep scheduling.
- Missed times are skipped, not replayed. A run can start within a five-second tick grace period. Reopening the app or saving/re-enabling an interval task restarts its interval countdown. Run now does not change the automatic cadence.
- Calendar schedules follow the **Mac's local timezone**, including timezone changes. A nonexistent spring-DST time is skipped for that day; a repeated fall-DST time runs only at its earliest occurrence.
- A task never overlaps itself. Due occurrences while it is already running are skipped, not queued. **Different tasks can run concurrently**; use separate worktrees/projects if concurrent edits would conflict.
- Pause stops future automatic starts; it does not stop a current run. **Run now** also works on paused tasks. **Stop** sends SIGTERM to the owned process group, then SIGKILL after two seconds if necessary. Normal app quit stops owned runs too. These actions do not undo file changes.
- Force-quitting/crashing Pompom can leave agent processes running, and tools that deliberately detach can escape process-group cleanup. On reopening, an unfinished recorded run is marked **Interrupted**, not automatically retried; check the session list/processes before running it again.
- **No permission bypass:** Claude uses `--permission-mode dontAsk`, so actions needing approval are denied rather than prompting. Pi uses its configured tools and trust rules; **Pi normally allows edits and shell execution without per-tool approval**. Unknown/untrusted Pi project resources follow Pi's normal non-interactive trust behavior; Pompom does not pass `--approve`.
- The working directory is **not a sandbox**. Agents can access files/services permitted by your user account, load configured hooks/extensions, and send prompts/data to their model providers. Scheduled runs can spend credits. No automatic retries or run-duration/budget limit; stop a runaway task manually. CLI success means its process exited successfully, not that every requested operation was performed.

Definitions and the latest run's combined stdout/stderr are stored in `~/.pompom/tasks.json` (new files `0600`, directories `0700`). Output keeps the last 64 KiB of raw bytes per task; earlier output is truncated. There is no full run history. The store is bounded to 8 MiB / 100 tasks, saved atomically, and corrupt/unsupported files are never silently overwritten. A file lock allows only one scheduler instance per profile. The scheduler rejects task stores owned by other users or writable by group/others, and rejects symlinked data directories. Initialization errors disable scheduling without disabling the session dashboard.

CLI discovery uses Pompom's inherited absolute `PATH` entries plus `~/.pi/agent/bin`, `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`, and `/bin`. If your CLI or Node runtime is installed elsewhere, start Pompom from a terminal with the correct `PATH`, or add its installation directory to your GUI environment, then restart Pompom. No login-shell startup scripts are executed by the scheduler.

## Status and privacy

- Hooks report lifecycle state; session monitoring never approves actions, reads terminal buffers, or alters conversations. Scheduled tasks explicitly send their saved prompts to fresh CLI processes.
- Pi uses `agent_settled`, not `agent_end`, so automatic retries/continuations stay busy. Extension dialogs report waiting.
- Claude uses prompt/tool/permission/stop events. Questions and MCP elicitations report waiting. Subagent hooks do not overwrite the parent session's status.
- Names/previews come only from text messages and hook metadata, not tool output, hidden reasoning, or transcript-directory scanning. Claude custom titles are captured on session start; live `/rename` changes may not appear until resume/restart.
- **Previews can contain secrets from your messages.** Metadata lives in `~/.pompom/sessions/`, with new directories mode `0700` and files mode `0600`. Monitoring does not upload metadata. Scheduled agents may send prompts and project data to their configured providers. Quit agents and remove that directory to clear retained previews; task prompts/output are stored separately in `~/.pompom/tasks.json` and may also contain secrets.
- Only live PIDs appear. PID plus process-start time prevents stale metadata from attaching to reused PIDs. Normal shutdown removes records; crashes can leave files that are ignored once the process exits.
- Status is the **last reported lifecycle event**, not a terminal inspection. Disabled/failing hooks, unsupported agent versions, interrupted runs, or another Claude Stop hook continuing a run can leave an outdated status until the next event. Each connected card shows its last event time. Claude hooks never block or approve operations, even when reporting fails.
- macOS-local CLI processes only. Remote/container sessions, separate subagent cards, Windows/Linux, and agents embedded in other apps without integrations are not supported. Discovery recognizes `pi`/`claude` process titles and standard Node CLI entrypoints; unusual launchers may remain undiscovered until hooked.

## Build and checks

```sh
npm run check
npm test
npm run build
cargo fmt --manifest-path src-tauri/Cargo.toml -- --check
cargo test --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
npm run tauri -- build
```

Build output: `src-tauri/target/release/bundle/`. Release bundles are unsigned; distribution outside your machine needs Apple signing/notarization.

Tests cover lifecycle transitions, real hook subprocesses, private metadata, PID reuse, corrupt records, filtering, safe/idempotent hook setup/removal, task validation/persistence, schedule/DST behavior, missed runs, stdin/argument isolation, bounded output, cancellation, and shutdown. Scheduler tests use fake local CLIs in temporary profiles, never paid model calls. Hook tests use temporary profiles, never your real agent settings.
