use crate::history::{home, Agent, Chat};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, Signal, System, UpdateKind};

pub fn search_path() -> Vec<PathBuf> {
    let mut paths: Vec<_> = std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .filter(|p| p.is_absolute())
                .collect()
        })
        .unwrap_or_default();
    if let Ok(home) = home() {
        paths.extend([
            home.join(".pi/agent/bin"),
            home.join(".local/bin"),
            home.join(".local/share/pi-node/current/bin"),
        ]);
    }
    if cfg!(unix) {
        paths
            .extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    }
    paths
}

pub fn executable(agent: Agent) -> Result<PathBuf, String> {
    find_executable(agent.command(), &search_path())
        .ok_or_else(|| format!("{} executable not found. Install it, sign in from your terminal, and restart Pompom with its directory in PATH.", agent.command()))
}

fn find_executable(name: &str, paths: &[PathBuf]) -> Option<PathBuf> {
    for dir in paths {
        let path = dir.join(if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.into()
        });
        if !path.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if path.metadata().ok()?.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        return Some(path);
    }
    None
}

pub fn snapshot() -> System {
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_exe(UpdateKind::Always)
            .with_cwd(UpdateKind::Always)
            .with_user(UpdateKind::Always),
    );
    system
}

fn same_user(system: &System, process: &Process) -> bool {
    let current = system.process(Pid::from_u32(std::process::id()));
    matches!((current.and_then(Process::user_id), process.user_id()), (Some(a), Some(b)) if a == b)
}

fn looks_like(process: &Process, agent: Agent) -> bool {
    let name = process.name().to_string_lossy().to_lowercase();
    if name == agent.command() || name == format!("{}.exe", agent.command()) {
        return true;
    }
    process.cmd().iter().skip(1).take(2).any(|arg| {
        let arg = arg.to_string_lossy().replace('\\', "/");
        match agent {
            Agent::Pi => arg.contains("/pi-coding-agent/") && arg.ends_with("/cli.js"),
            Agent::Claude => {
                arg.contains("/@anthropic-ai/claude-code/") && arg.ends_with("/cli.js")
            }
        }
    })
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub pid: u32,
    pub started: u64,
    pub verified: bool,
}

// Probe help first: older CLIs must never interpret an unknown command as a prompt.
pub fn claude_registry() -> Vec<Value> {
    let Ok(exe) = executable(Agent::Claude) else {
        return Vec::new();
    };
    registry_from(&exe)
}

fn lists_agents(help: &str) -> bool {
    help.split_once("Commands:").is_some_and(|(_, commands)| {
        commands
            .lines()
            .any(|line| line.split_whitespace().next() == Some("agents"))
    })
}

fn registry_from(exe: &Path) -> Vec<Value> {
    let Some(help) = cli_stdout(exe, &["--help"]) else {
        return Vec::new();
    };
    if !lists_agents(&String::from_utf8_lossy(&help)) {
        return Vec::new();
    }
    cli_stdout(exe, &["agents", "--json"])
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn cli_stdout(exe: &Path, args: &[&str]) -> Option<Vec<u8>> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static READING: AtomicBool = AtomicBool::new(false);
    if READING.swap(true, Ordering::AcqRel) {
        return None;
    }
    let Ok(mut child) = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        READING.store(false, Ordering::Release);
        return None;
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        READING.store(false, Ordering::Release);
        return None;
    };
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.take(2 * 1024 * 1024 + 1).read_to_end(&mut bytes);
        let bytes = (result.is_ok() && bytes.len() <= 2 * 1024 * 1024).then_some(bytes);
        READING.store(false, Ordering::Release);
        let _ = sender.send(bytes);
    });
    let start = Instant::now();
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    // A descendant can inherit stdout; never wait indefinitely or start more readers if it stays open.
    let bytes = receiver
        .recv_timeout(Duration::from_millis(100))
        .ok()
        .flatten();
    if success {
        bytes
    } else {
        None
    }
}

fn registry_matches(entry: &Value, id: &str, pid: u32) -> bool {
    entry["sessionId"].as_str() == Some(id) && entry["pid"].as_u64() == Some(pid as u64)
}

pub fn conflicts(chat: &Chat, owned: &HashSet<u32>) -> Vec<Conflict> {
    let system = snapshot();
    let registry = if chat.agent == Agent::Claude {
        claude_registry()
    } else {
        Vec::new()
    };
    let expected_exe = executable(chat.agent)
        .ok()
        .and_then(|p| p.canonicalize().ok());
    let project = chat.project.canonicalize().ok();
    system
        .processes()
        .iter()
        .filter_map(|(pid, process)| {
            if owned.contains(&pid.as_u32())
                || !same_user(&system, process)
                || !looks_like(process, chat.agent)
            {
                return None;
            }
            let record = registry
                .iter()
                .find(|e| registry_matches(e, &chat.session_id, pid.as_u32()));
            let verified = chat.agent == Agent::Claude
                && record.is_some()
                && expected_exe.as_deref().is_some_and(|expected| {
                    process.exe().and_then(|p| p.canonicalize().ok()).as_deref() == Some(expected)
                });
            let cwd = process.cwd().and_then(|p| p.canonicalize().ok());
            let same_project = project.is_some() && cwd == project;
            if !verified && !same_project && cwd.is_some() {
                return None;
            }
            Some(Conflict {
                pid: pid.as_u32(),
                started: process.start_time(),
                verified,
            })
        })
        .collect()
}

pub fn takeover(
    chat: &Chat,
    pid: u32,
    started: u64,
    owned: &HashSet<u32>,
) -> Result<Vec<ProcessToken>, String> {
    if !conflicts(chat, owned)
        .iter()
        .any(|c| c.pid == pid && c.started == started && c.verified)
    {
        return Err("Session ownership could not be verified. Close the original agent manually, then retry.".into());
    }
    let system = snapshot();
    let process = system
        .process(Pid::from_u32(pid))
        .ok_or("Original agent already exited; retry opening the chat")?;
    if process.start_time() != started || !same_user(&system, process) {
        return Err("Process identity changed; refusing takeover".into());
    }
    if cfg!(windows) {
        return Err(
            "Graceful external takeover is not verified on Windows. Close the agent manually."
                .into(),
        );
    }
    let expected_exe = executable(Agent::Claude)?
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if process.exe().and_then(|p| p.canonicalize().ok()).as_ref() != Some(&expected_exe) {
        return Err("Agent executable changed; refusing takeover".into());
    }
    stop_tree(pid, started)
}

pub fn wait_for_exit(tokens: &[ProcessToken], timeout: Duration) -> Result<(), String> {
    let start = Instant::now();
    while tokens_alive(tokens) {
        if start.elapsed() >= timeout {
            return Err("Agent or its tools did not exit. No force-kill was sent; close them manually before resuming.".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

pub type ProcessToken = (u32, u64);

pub fn tokens_alive(tokens: &[ProcessToken]) -> bool {
    if tokens.is_empty() {
        return false;
    }
    let mut system = System::new();
    let pids: Vec<_> = tokens.iter().map(|(pid, _)| Pid::from_u32(*pid)).collect();
    system.refresh_processes(ProcessesToUpdate::Some(&pids), true);
    tokens.iter().any(|(pid, started)| {
        system.process(Pid::from_u32(*pid)).is_some_and(|p| {
            p.start_time() == *started && p.status() != sysinfo::ProcessStatus::Zombie
        })
    })
}

pub fn stop_tree(pid: u32, started: u64) -> Result<Vec<ProcessToken>, String> {
    let system = snapshot();
    let Some(process) = system.process(Pid::from_u32(pid)) else {
        return Ok(Vec::new());
    };
    if process.start_time() != started || !same_user(&system, process) {
        return Err("Process identity changed; refusing shutdown".into());
    }
    if cfg!(windows) {
        return Err(
            "Exit the agent inside its terminal; graceful Windows signalling is not verified."
                .into(),
        );
    }
    let mut pids = vec![Pid::from_u32(pid)];
    let mut index = 0;
    while index < pids.len() {
        let parent = pids[index];
        let children: Vec<_> = system
            .processes()
            .iter()
            .filter(|(id, p)| {
                p.parent() == Some(parent) && same_user(&system, p) && !pids.contains(id)
            })
            .map(|(id, _)| *id)
            .collect();
        pids.extend(children);
        index += 1;
    }
    let mut tokens = Vec::new();
    for id in pids.into_iter().rev() {
        if let Some(p) = system.process(id) {
            tokens.push((id.as_u32(), p.start_time()));
            // Revalidate immediately before signalling to avoid targeting a reused PID.
            let mut fresh = System::new();
            fresh.refresh_processes(ProcessesToUpdate::Some(&[id]), true);
            if let Some(current) = fresh
                .process(id)
                .filter(|v| v.start_time() == p.start_time())
            {
                // Keep every token even if signalling fails; callers must wait or refuse to quit.
                let _ = current.kill_with(Signal::Term);
            }
        }
    }
    Ok(tokens)
}

pub fn registry_session(entry: &Value, pid: u32) -> Option<&str> {
    if entry["pid"].as_u64() != Some(pid as u64) {
        return None;
    }
    let id = entry["sessionId"].as_str()?;
    uuid::Uuid::parse_str(id).ok()?;
    Some(id)
}

pub fn start_time(pid: u32) -> Option<u64> {
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true);
    system.process(Pid::from_u32(pid)).map(Process::start_time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn probes_command_support_before_listing_without_prompting_old_clis() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("fake claude");
        let marker = dir.path().join("unexpected-command");
        std::fs::write(&exe, format!("#!/bin/sh\nif [ \"$1\" = '--help' ]; then printf 'Usage: claude [prompt]\\n'; else touch '{}'; fi\n", marker.display())).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(registry_from(&exe).is_empty());
        assert!(!marker.exists());
        std::fs::write(&exe, "#!/bin/sh\nif [ \"$1\" = '--help' ]; then printf 'Commands:\\n  agents [options]  Manage background agents\\n'; else printf '[{\"sessionId\":\"34b533ce-213a-4f2c-94cf-bbfc4163c974\",\"pid\":42}]'; fi\n").unwrap();
        let entries = registry_from(&exe);
        assert_eq!(
            registry_session(&entries[0], 42),
            Some("34b533ce-213a-4f2c-94cf-bbfc4163c974")
        );
        assert!(!lists_agents("Examples:\n agents --json\n"));
        assert!(!lists_agents("Commands:\n  agents-extra\n"));
    }

    #[test]
    fn registry_requires_exact_session_and_numeric_pid() {
        let entry = serde_json::json!({"sessionId":"abc-123", "pid":42});
        assert!(registry_matches(&entry, "abc-123", 42));
        assert!(!registry_matches(&entry, "abc", 42));
        assert!(!registry_matches(&entry, "abc-123", 43));
        assert!(!registry_matches(
            &serde_json::json!({"id":"abc-123","pid":"42"}),
            "abc-123",
            42
        ));
    }

    #[test]
    fn cwd_is_not_enough_to_authorize_takeover() {
        let chat = Chat {
            key: "test".into(),
            agent: Agent::Pi,
            session_id: "test".into(),
            path: PathBuf::new(),
            project: home().unwrap(),
            title: "test".into(),
            modified: 0,
        };
        assert!(takeover(&chat, std::process::id(), 0, &HashSet::new()).is_err());
    }

    #[test]
    fn executable_search_does_not_interpret_shell_text() {
        assert!(find_executable("pi; echo bad", &[PathBuf::from("/usr/bin")]).is_none());
    }

    #[test]
    fn rejects_wrong_start_time_before_sending_signal() {
        assert!(stop_tree(std::process::id(), 0).is_err());
    }
}
