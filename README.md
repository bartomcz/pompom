# Pompom

Local Claude Code and Pi conversations, with real agent terminals inside a Tauri desktop app.

## Run

Requires Node.js 22.18+, Rust 1.92+, Tauri platform prerequisites, and at least one installed coding agent. On macOS, install Xcode command-line tools. Sign in to Claude Code/Pi from your normal terminal first.

```sh
npm ci
npm run desktop
```

- Saved chats are grouped by project, newest first. Search titles and project paths.
- Click a chat to resume it. **New chat** takes a profile and an existing absolute project-folder path; previously discovered folders are suggested.
- **Profiles** opens the in-app editor for named Claude Code/Pi launch settings. Default profiles have no extra arguments. Create, edit, or delete profiles there, or use **Edit profiles** from New chat.
- **Open terminals** includes agents started in Pompom, even before their first message is saved. Switching views keeps them running.
- **Stop agent** requests shutdown. Once it exits, **Close terminal** removes the terminal view, not its saved conversation.
- Closing Pompom asks for confirmation whenever its agents are running. It waits for shutdown and stays open if agents/tools do not exit. It never silently force-kills them.
- Reopening Pompom restores selection only. No agent starts until you open a chat.
- Cmd/Ctrl+K focuses search. Agent commands, permissions, model selection, and keyboard shortcuts remain native to each agent.

`npm run dev` alone shows the frontend in a browser; discovery and terminals require the desktop app. The initial local-history scan may take a moment. Unchanged files are cached; the list refreshes every five seconds.

## Existing sessions and takeover

No extension or hook installation is required. Pompom discovers persisted conversations under:

- Claude Code: `~/.claude/projects/`, or `CLAUDE_CONFIG_DIR/projects/`.
- Pi: `~/.pi/agent/sessions/`, respecting `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, and the global Pi `sessionDir` setting.

These locations are read, never rewritten by Pompom. Explicit session names take priority; otherwise the first user message becomes a shortened title. Missing project folders remain listed but cannot be opened until restored. Individual JSONL records over 2 MiB are skipped to bound memory; a missing title falls back to the session ID.

Arbitrary custom CLI session directories/profiles, ephemeral sessions, subagents, and remote/cloud conversations are not automatically discovered. Configured locations must be absolute. Set environment overrides before launching Pompom.

Opening a saved conversation starts a new CLI process; it does not attach to an arbitrary terminal. Pompom checks for conflicting agent processes first:

- **Verified current owner:** offers confirmed takeover, requests graceful shutdown of that process and its observed tools, waits, then resumes. Verification requires Claude's `agents --json` command to expose an exact `sessionId` and numeric `pid`, matching a live process owned by your user and the installed executable. Unknown/older registry formats fall back to manual close.
- **Unverified owner:** asks you to close the original agent manually, then retry. Matching project folders or original `--session` arguments are not proof: agents can switch conversations internally. This conservative fallback can also block opening a different saved chat in the same project.

Pi 1.7+ supplies authenticated native terminal metadata to track session changes inside Pompom, without extensions. Claude's registry is used when available. With older agents or unavailable ownership metadata, use Pompom's sidebar to open conversations and do not independently resume the same conversation in multiple clients.

**There is no universal cross-agent session lock.** Custom/unrecognized launchers and races with another client can evade detection. After a failed takeover, finish closing the original agent and any remaining tools before trying again, including after restarting Pompom. Takeover may interrupt work or lose output not yet persisted by the agent; completed file edits are not rolled back.

## Profiles and resume arguments

Profiles accept CLI arguments, without the executable: for example, Claude `--model opus --permission-mode plan`, or Pi `--model opus --thinking high`. Quote values containing spaces. Arguments are parsed into literal argument arrays: no shell commands, environment-variable expansion, globbing, or `~` expansion.

Only known interactive options are accepted. Session selection/IDs/forking, custom session/config directories, ephemeral sessions, non-interactive/background/cloud modes, commands, initial prompts, unknown flags (including extension-defined flags), and combined short flags are rejected. Pi values must be separate (`--model opus`, not `--model=opus`). Profiles do not sandbox agents; permission-bypass flags remain dangerous.

Pompom stores profiles and per-session argument snapshots in `~/.pompom/profiles.json`. Writes use a private temporary file and atomic replacement, with a lock to avoid concurrent app writes dropping changes. Invalid JSON is reported, never silently replaced. The file is limited to 4 MiB; profiles to 128 and each argument list to 128 arguments / 8 KiB.

On startup, Pompom migrates an existing `profiles.json` from its former Tauri app-data directory (`~/Library/Application Support/com.bartomcz.pompom/` on macOS), only if the new file does not exist. Migration validates and atomically saves the new file before removing the old one; an existing destination is never overwritten. Close older running app copies before upgrading. The old lock file is retained to avoid disrupting their locks.

New chats save their launch arguments for future resume. Editing or deleting a profile does not change existing snapshots. Pi association requires its authenticated native session metadata (Pi 1.7+); internal session changes are associated when agent ownership/session metadata is available. Chats created outside Pompom or before profiles have no snapshot and resume with the agent's current settings. Pompom cannot recover their original flags. Snapshots replay launch arguments, not model/tool changes made interactively after launch. Agent upgrades, external config, and referenced files can still change effective behavior.

**Arguments and snapshots are plain text.** Use agent-native authentication instead of putting API keys or secrets in profiles. Deleting a profile intentionally keeps its chat snapshots. Removing `profiles.json` removes both profiles and resume arguments; it does not delete agent conversations.

## Privacy and process handling

Discovery, search, and titles stay local. Titles can reveal sensitive prompt text. Pompom does not maintain a second transcript database, call model APIs itself, or send an initial prompt. Agents retain their own storage, authentication, settings, network behavior, extensions, and trust prompts. Resume replays Pompom's saved profile arguments when available, alongside the agent's current configuration. One-off CLI flags from external terminals cannot be reliably recovered. Do not assume a past read-only/tool restriction is preserved unless the agent itself persists it. Their tools still run with your user account; the project folder is not a sandbox.

Pompom launches fixed agent executables with argument arrays, not interpolated shell commands. It searches absolute `PATH` entries plus common macOS/Linux install locations, including `~/.pi/agent/bin` and `~/.local/bin`. If an agent is missing, launch Pompom with the correct `PATH`; shell startup files are not evaluated. Normal agent startup may perform the agent's usual network or extension initialization.

Terminal output uses bounded IPC backpressure. Input is limited to 1 MiB queued per terminal, with 8 KiB chunks. Up to 32 terminal views can be open; close exited views to free slots. Webview reload reconnects running terminals and requests a redraw, but does not restore previous terminal scrollback.

On normal quit, only app-owned agents and observed descendant tools receive shutdown requests. Deliberately detached tools, crashes, force quit, OS termination, and agents that ignore shutdown can still leave processes running. Check them manually before resuming the same work elsewhere.

## Platform status

Cross-platform terminal/process dependencies are used. macOS is the initial build/test platform. Windows/Linux are **not yet validated**. Windows graceful termination uses terminal keyboard interrupts, not `TerminateProcess`; manual exit may be needed. Windows npm `.cmd` agent shims are not yet supported by executable discovery. Do not treat this as verified Windows/Linux support.

## Checks

```sh
npm run check
npm test
npm run build
cargo fmt --manifest-path src-tauri/Cargo.toml -- --check
cargo test --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
npm run tauri -- build --debug --no-bundle
```

Tests use temporary session fixtures and fake local agents, never paid model calls. Product decisions and implementation scope are in [PLAN.md](PLAN.md).

## Package

```sh
npm run tauri -- build
```

Native bundles are written to `src-tauri/target/release/bundle/`. macOS bundles use ad-hoc signing (`signingIdentity: "-"`) to seal the app's executable and resources without an Apple certificate. Smooth public distribution still needs Developer ID signing and Apple notarization.

### Automatic macOS releases

Every push to `main` runs frontend and Rust checks, builds an Apple Silicon (`aarch64`) `.dmg`, verifies the app signature and disk-image integrity, and publishes it to [GitHub Releases](https://github.com/bartomcz/pompom/releases). Intel Macs are not supported by these downloads. Failed checks/builds do not publish a release.

The workflow is in [`.github/workflows/release.yml`](.github/workflows/release.yml). Tags use `build-<run number>-<attempt>` so each push and rerun gets a separate release without changing the app version. GitHub Actions must be enabled; publishing uses the built-in `GITHUB_TOKEN` with `contents: write`, with no additional secrets.

Downloads are ad-hoc signed, not signed with an Apple Developer ID or notarized. macOS Gatekeeper may block opening them. Older releases without bundle signing can show an “app is damaged” error; replace those with a newer release. Only approve an exception in **System Settings → Privacy & Security** if you trust the release; do not disable Gatekeeper globally.
