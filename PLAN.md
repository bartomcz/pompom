# Pompom MVP

## Agreed product

A local desktop launcher for Claude Code and Pi conversations, with the agents' real interactive terminals embedded in the app. No replacement chat renderer, model API, account system, scheduler, or required agent extension.

- Discover saved local conversations from both agents; group by project and sort by recent activity.
- Search titles and project paths. Use the first user message, shortened to one line, when no explicit title exists.
- Click a conversation to resume it in an embedded terminal. Starting a new chat asks for profile and existing project folder. Profiles choose Claude Code/Pi and CLI arguments through an in-app editor.
- Switching views keeps app-owned agents running. Show open terminals separately, including chats not yet saved by their agent.
- Restore selection on startup, but never start agents automatically.
- Confirm quitting whenever app-owned agents are running. Request shutdown, wait for exit, and keep the app open if shutdown fails. Never stop unrelated sessions on quit.
- External takeover requires confirmation and independently verified current session ownership. Request graceful shutdown, wait for exit, then resume. No automatic force-kill. When ownership cannot be verified, ask the user to close the original agent manually.
- No required extensions, hooks, permission bypasses, shell command interpolation, or direct modification of agent configuration/transcripts.

## Implementation

- Keep Tauri 2, vanilla TypeScript, Vite, and Rust.
- Use xterm.js with its fit addon and portable-pty for real terminal input/output, resizing, and native permission prompts.
- Rust owns child processes and PTYs. Expose bounded terminal input/output through Tauri IPC; restrict commands to the main local window.
- Read agent JSONL metadata locally. Cache unchanged files, bound individual records, tolerate partial final records, and report unreadable locations. Do not copy transcripts into a second database or index message history.
- Discover default/configured session roots. Arbitrary custom CLI session directories, ephemeral conversations, and remote/cloud sessions are not automatically discoverable.
- Use Claude's active-session registry only when its output supplies an exact session ID and live process identity. Revalidate process owner, executable, and start time immediately before signalling.
- Pi can switch conversations internally, so original process arguments or matching project folders are not sufficient proof of current session ownership. Fall back to manual close for unverified external sessions.
- Preserve native agent settings/authentication and trust prompts. New chats do not receive an automatic prompt.
- Store profiles and immutable per-session launch-argument snapshots in `~/.pompom/profiles.json`, with atomic writes and writer locking. Migrate the former app-data file only when the destination does not exist; remove the source only after a validated atomic save. Reject flags that interfere with interactive mode or session discovery/ownership. Profile edits/deletion affect new chats only; replay snapshots on resume.
- Use portable dependencies. Validate macOS first; Windows/Linux remain unverified until tested on those platforms. Graceful Windows process shutdown may require manual intervention.

## Build sequence

1. Session metadata discovery and parser tests.
2. Embedded terminal lifecycle, input/output, resize, and fake-agent PTY tests.
3. Project sidebar, search, new-chat flow, running terminal switching, and quit confirmation.
4. Conservative external conflict detection and verified takeover.
5. Formatting, TypeScript build, Rust tests/clippy, desktop build, and available UI checks.

## Known limits / acceptance checks

- A saved conversation is not a running terminal. Resuming never means attaching to arbitrary existing terminal processes.
- Generic uninstrumented agents do not provide a universal busy/idle or ownership API. Never claim that absence of a match proves no other client exists. Show a manual-close acknowledgement when ownership is unknown.
- First-message titles may contain sensitive text; all discovery and titles remain local.
- Interrupted work may lose unpersisted output. Completed file edits are not rolled back. Forced OS termination can leave child processes; normal quit must wait for app-owned children to exit.
- Test corrupt/partial JSONL, explicit names, missing project folders, paths with spaces, exact process matching, rejected unverified takeover, terminal output/input and resize, agent exit, and shutdown timeout behavior without paid model calls.
- Resume uses the installed agent's current configuration plus a saved Pompom argument snapshot when available. External/older chats' one-off CLI flags cannot be reconstructed reliably. Pi snapshot association requires native session metadata (1.7+); internal session changes depend on available metadata. Snapshots do not capture interactive model/tool changes or freeze external config.

## Validation completed

- Formatting, TypeScript checks, and frontend production build passed.
- 5 TypeScript tests and 25 Rust tests passed, including real fake-agent PTYs, large-output backpressure, ordered exit, shutdown timeout without force-kill, safe CLI capability probing, closing during an in-flight launch, profile parsing/validation, literal launch/resume argv, immutable snapshots, concurrent writes, private permissions, corrupt/oversized storage protection, and migration success/no-overwrite/failure safety.
- Rust clippy passed with warnings denied.
- Mocked browser UI smoke passed: no startup launch, safe text titles, search, profile create/edit/validation/delete confirmation and failure, profile selection with project preservation, missing/empty/corrupt profiles, resume requests without profile overrides, terminal IO/resize, switching, quit cancellation/failure, conflict/takeover dialogs, stop/close, and browser fallback.
- macOS debug desktop build passed; native app stayed running through an eight-second startup smoke with no chats opened.
- Not validated: paid/live conversations, real external takeover, packaged installers, Windows, or Linux.
