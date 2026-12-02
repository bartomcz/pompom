use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, path::Path, process::Command};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Pi,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Busy,
    Waiting,
    Unknown,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    provider: Provider,
    pid: u32,
    process_start: String,
    session_id: String,
    #[serde(default)]
    session_file: Option<String>,
    cwd: String,
    name: String,
    preview: String,
    status: Status,
    reason: String,
    updated_at: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub provider: Provider,
    pub pid: u32,
    pub cwd: String,
    pub name: String,
    pub can_continue: bool,
    #[serde(skip_serializing)]
    pub process_start: String,
    #[serde(skip_serializing)]
    pub session_id: Option<String>,
    #[serde(skip_serializing)]
    pub session_file: Option<String>,
    preview: String,
    status: Status,
    reason: String,
    uptime: String,
    updated_at: Option<u64>,
}

#[derive(Serialize)]
pub struct Snapshot {
    pub sessions: Vec<Session>,
    warnings: Vec<String>,
}

#[derive(Debug)]
struct Process {
    pid: u32,
    start: String,
    uptime: String,
    provider: Option<Provider>,
}

fn provider_for(command: &str) -> Option<Provider> {
    let mut args = command.split_whitespace();
    let executable = Path::new(args.next()?).file_name()?.to_str()?;
    match executable {
        "claude" => Some(Provider::Claude),
        "pi" => Some(Provider::Pi),
        "node" | "nodejs" => {
            let script = args.next()?;
            if script.ends_with("/pi-coding-agent/dist/cli.js") {
                Some(Provider::Pi)
            } else if script.ends_with("/@anthropic-ai/claude-code/cli.js") {
                Some(Provider::Claude)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_process(line: &str) -> Option<Process> {
    let fields: Vec<_> = line.split_whitespace().collect();
    if fields.len() < 9 {
        return None;
    }
    Some(Process {
        pid: fields[0].parse().ok()?,
        uptime: fields[2].to_string(),
        start: fields[3..8].join(" "),
        provider: provider_for(&fields[8..].join(" ")),
    })
}

fn read_records(directory: &Path, warnings: &mut Vec<String>) -> Vec<Record> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return vec![],
        Err(_) => {
            warnings.push("Cannot read ~/.pompom/sessions. Check directory permissions.".into());
            return vec![];
        }
    };
    let mut records = vec![];
    for entry in entries.flatten() {
        if entry.path().extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let record = (|| {
            let metadata = fs::symlink_metadata(entry.path()).ok()?;
            if !metadata.is_file() || metadata.len() > 16_384 {
                return None;
            }
            let record: Record = serde_json::from_slice(&fs::read(entry.path()).ok()?).ok()?;
            if record.pid == 0
                || record.session_id.len() > 512
                || record.process_start.len() > 128
                || record.session_file.as_ref().is_some_and(|path| {
                    path.len() > 4096 || path.contains('\0') || !Path::new(path).is_absolute()
                })
                || [&record.cwd, &record.name, &record.preview, &record.reason]
                    .iter()
                    .any(|value| value.len() > 4096)
            {
                return None;
            }
            Some(record)
        })();
        if let Some(record) = record {
            records.push(record);
        } else if !warnings
            .iter()
            .any(|message| message.starts_with("Ignored"))
        {
            warnings.push("Ignored unreadable or invalid session metadata.".into());
        }
    }
    records
}

fn merge(processes: Vec<Process>, records: Vec<Record>) -> Vec<Session> {
    let mut records: HashMap<_, _> = records
        .into_iter()
        .map(|record| (record.pid, record))
        .collect();
    processes
        .into_iter()
        .filter_map(|process| {
            let record = records
                .remove(&process.pid)
                .filter(|record| record.process_start == process.start);
            let provider = record
                .as_ref()
                .map(|record| record.provider.clone())
                .or(process.provider)?;
            let mut session = Session {
                id: format!("{}:{}", process.pid, process.start),
                provider,
                pid: process.pid,
                process_start: process.start,
                session_id: None,
                session_file: None,
                can_continue: false,
                cwd: String::new(),
                name: String::new(),
                preview: String::new(),
                status: Status::Unknown,
                reason: "Install hooks, then restart or reload this session to connect.".into(),
                uptime: process.uptime,
                updated_at: None,
            };
            if let Some(record) = record {
                session.can_continue = !record.session_id.is_empty()
                    && (session.provider == Provider::Claude || record.session_file.is_some());
                session.session_id = Some(record.session_id);
                session.session_file = record.session_file;
                session.cwd = record.cwd;
                session.name = record.name;
                session.preview = record.preview;
                session.status = record.status;
                session.reason = record.reason;
                session.updated_at = Some(record.updated_at);
            }
            Some(session)
        })
        .collect()
}

fn parse_directories(output: &str) -> HashMap<u32, String> {
    let mut directories = HashMap::new();
    let mut pid = None;
    for line in output.lines() {
        if let Some(value) = line.strip_prefix('p') {
            pid = value.parse::<u32>().ok();
        } else if let (Some(pid), Some(path)) = (pid, line.strip_prefix('n')) {
            directories.insert(pid, path.to_string());
        }
    }
    directories
}

pub fn scan() -> Result<Snapshot, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    scan_at(Path::new(&home))
}

pub fn scan_at(home: &Path) -> Result<Snapshot, String> {
    if !cfg!(target_os = "macos") {
        return Err("Session discovery currently supports macOS only.".into());
    }
    let output = Command::new("/bin/ps")
        .args(["-x", "-o", "pid=,ppid=,etime=,lstart=,command="])
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| format!("Cannot list processes: {error}"))?;
    if !output.status.success() {
        return Err("Process discovery failed. Check macOS process permissions.".into());
    }
    let processes = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(parse_process)
        .collect();
    let mut warnings = vec![];
    let records = read_records(&home.join(".pompom/sessions"), &mut warnings);
    let mut sessions = merge(processes, records);
    let missing: Vec<_> = sessions
        .iter()
        .filter(|session| session.cwd.is_empty())
        .map(|session| session.pid.to_string())
        .collect();
    if !missing.is_empty() {
        match Command::new("/usr/sbin/lsof")
            .args([
                "-n",
                "-P",
                "-a",
                "-p",
                &missing.join(","),
                "-d",
                "cwd",
                "-Fn",
            ])
            .output()
        {
            Ok(output) => {
                let directories = parse_directories(&String::from_utf8_lossy(&output.stdout));
                for session in &mut sessions {
                    if session.cwd.is_empty() {
                        session.cwd = directories.get(&session.pid).cloned().unwrap_or_default();
                    }
                }
            }
            Err(_) => warnings.push("Project paths unavailable: could not run lsof.".into()),
        }
    }
    Ok(Snapshot { sessions, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROCESS: &str = "42 1 01:23 Mon Dec 1 22:00:00 2026 pi";

    fn record(start: &str) -> Record {
        serde_json::from_value(serde_json::json!({
            "provider": "pi", "pid": 42, "processStart": start,
            "sessionId": "session", "cwd": "/project", "name": "Fix login",
            "preview": "Working", "status": "busy", "reason": "Running", "updatedAt": 1
        }))
        .unwrap()
    }

    #[test]
    fn detects_only_agent_executables() {
        assert_eq!(provider_for("pi"), Some(Provider::Pi));
        assert_eq!(
            provider_for("/opt/bin/claude --resume"),
            Some(Provider::Claude)
        );
        assert_eq!(
            provider_for("node /x/@earendil-works/pi-coding-agent/dist/cli.js"),
            Some(Provider::Pi)
        );
        for command in [
            "bash -c pi",
            "rg claude",
            "node server.js",
            "claude-helper",
            "python pi",
        ] {
            assert_eq!(provider_for(command), None);
        }
        assert!(parse_process("bad output").is_none());
    }

    #[test]
    fn joins_metadata_only_to_same_process_incarnation() {
        let process = parse_process(PROCESS).unwrap();
        let current = record(&process.start);
        let sessions = merge(vec![process], vec![current]);
        assert_eq!(sessions[0].status, Status::Busy);
        assert_eq!(sessions[0].name, "Fix login");
        let sessions = merge(
            vec![parse_process(PROCESS).unwrap()],
            vec![record("old start")],
        );
        assert_eq!(sessions[0].status, Status::Unknown);
        assert!(sessions[0].preview.is_empty());
    }

    #[test]
    fn excludes_closed_sessions_but_includes_hooked_sdk_processes() {
        assert!(merge(vec![], vec![record("old")]).is_empty());
        let process = parse_process(&PROCESS.replace("2026 pi", "2026 node host.js")).unwrap();
        let current = record(&process.start);
        assert_eq!(merge(vec![process], vec![current]).len(), 1);
    }

    #[test]
    fn parses_paths_with_spaces() {
        let paths = parse_directories("p42\nn/Users/test/my project\np43\nn/tmp/other\n");
        assert_eq!(paths[&42], "/Users/test/my project");
        assert_eq!(paths[&43], "/tmp/other");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn discovers_live_process_and_its_directory() {
        struct Child(std::process::Child);
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let child = Child(
            Command::new("/bin/bash")
                .args(["-c", "exec -a pi /bin/sleep 10"])
                .spawn()
                .unwrap(),
        );
        let mut found = None;
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            found = scan()
                .unwrap()
                .sessions
                .into_iter()
                .find(|session| session.pid == child.0.id());
            if found.is_some() {
                break;
            }
        }
        let session = found.expect("Live pi process should be discovered");
        assert_eq!(session.status, Status::Unknown);
        assert_eq!(session.provider, Provider::Pi);
        assert!(!session.cwd.is_empty());
    }

    #[test]
    fn skips_corrupt_and_oversized_records() {
        let directory = std::env::temp_dir().join(format!("pompom-test-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("bad.json"), "{").unwrap();
        fs::write(directory.join("huge.json"), vec![b' '; 16_385]).unwrap();
        let mut warnings = vec![];
        assert!(read_records(&directory, &mut warnings).is_empty());
        assert_eq!(warnings.len(), 1);
        fs::remove_dir_all(directory).unwrap();
    }
}
