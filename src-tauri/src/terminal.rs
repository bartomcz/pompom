use crate::{
    history::{Agent, Chat},
    processes::{self, ProcessToken},
};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{Read, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::ipc::Channel;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalInfo {
    pub id: String,
    pub agent: Agent,
    pub project: PathBuf,
    pub title: String,
    pub chat_key: Option<String>,
    pub session_id: Option<String>,
    pub resume_token: String,
    #[serde(skip)]
    pub profile: Option<crate::profiles::Snapshot>,
    pub running: bool,
}

#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum TerminalEvent {
    Data { sequence: u64, data: Vec<u8> },
    Exit { code: Option<u32> },
    Error { message: String },
}

#[derive(Default)]
struct Output {
    channel: Option<Channel<TerminalEvent>>,
    queue: VecDeque<(u64, Vec<u8>)>,
    sequence: u64,
    pending: bool,
    eof: bool,
    exit_code: Option<u32>,
    exit_sent: bool,
}

impl Output {
    fn send_next(&mut self) {
        if self.pending {
            return;
        }
        if let (Some(channel), Some((sequence, data))) = (&self.channel, self.queue.front()) {
            self.pending = channel
                .send(TerminalEvent::Data {
                    sequence: *sequence,
                    data: data.clone(),
                })
                .is_ok();
        }
        if self.queue.is_empty() && self.eof && !self.exit_sent {
            if let (Some(channel), Some(code)) = (&self.channel, self.exit_code) {
                self.exit_sent = channel
                    .send(TerminalEvent::Exit { code: Some(code) })
                    .is_ok();
            }
        }
    }
}

pub struct Terminal {
    info: Mutex<TerminalInfo>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    pub pid: u32,
    started: u64,
    exited: AtomicBool,
    closed: AtomicBool,
    known_session: AtomicBool,
    descendants: Mutex<Vec<ProcessToken>>,
    output: Mutex<Output>,
    drained: Condvar,
}

impl Terminal {
    pub fn spawn(
        mut info: TerminalInfo,
        command: CommandBuilder,
        rows: u16,
        cols: u16,
        channel: Channel<TerminalEvent>,
    ) -> Result<Arc<Self>, String> {
        let pair = native_pty_system()
            .openpty(size(rows, cols)?)
            .map_err(|e| e.to_string())?;
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|e| e.to_string())?;
        drop(pair.slave);
        let pid = child.process_id().ok_or("Agent process ID unavailable")?;
        let started = processes::start_time(pid).unwrap_or(0);
        info.running = true;
        let terminal = Arc::new(Self {
            info: Mutex::new(info),
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            child: Mutex::new(child),
            pid,
            started,
            exited: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            known_session: AtomicBool::new(false),
            descendants: Mutex::new(Vec::new()),
            output: Mutex::new(Output {
                channel: Some(channel),
                ..Output::default()
            }),
            drained: Condvar::new(),
        });
        let output = Arc::clone(&terminal);
        std::thread::spawn(move || {
            let mut buffer = [0; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        let mut state = output.output.lock().unwrap();
                        // One in-flight IPC chunk; at most 64 KiB queued. Hidden views still acknowledge writes.
                        while state.queue.len() >= 8 && !output.closed.load(Ordering::Acquire) {
                            state = output.drained.wait(state).unwrap();
                        }
                        if output.closed.load(Ordering::Acquire) {
                            break;
                        }
                        state.sequence += 1;
                        let sequence = state.sequence;
                        state.queue.push_back((sequence, buffer[..count].to_vec()));
                        state.send_next();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    // Unix PTYs commonly return EIO once the slave closes.
                    Err(error) if error.raw_os_error() == Some(5) => break,
                    Err(error) => {
                        output.emit(TerminalEvent::Error {
                            message: error.to_string(),
                        });
                        break;
                    }
                }
            }
            let mut state = output.output.lock().unwrap();
            state.eof = true;
            state.send_next();
        });
        let monitor = Arc::clone(&terminal);
        std::thread::spawn(move || loop {
            let status = monitor.child.lock().unwrap().try_wait();
            match status {
                Ok(Some(status)) => {
                    monitor.exited.store(true, Ordering::Release);
                    let mut state = monitor.output.lock().unwrap();
                    state.exit_code = Some(status.exit_code());
                    state.send_next();
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(error) => {
                    monitor.emit(TerminalEvent::Error {
                        message: format!("Cannot inspect agent exit: {error}"),
                    });
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        });
        Ok(terminal)
    }

    fn emit(&self, event: TerminalEvent) {
        if let Some(channel) = &self.output.lock().unwrap().channel {
            let _ = channel.send(event);
        }
    }

    pub fn info(&self) -> TerminalInfo {
        let mut info = self.info.lock().unwrap().clone();
        info.running = self.running();
        info
    }

    pub fn running(&self) -> bool {
        !self.exited.load(Ordering::Acquire)
            || processes::tokens_alive(&self.descendants.lock().unwrap())
    }

    pub fn attach(&self, channel: Channel<TerminalEvent>) {
        let mut output = self.output.lock().unwrap();
        output.channel = Some(channel);
        output.pending = false;
        output.exit_sent = false;
        output.send_next();
    }

    pub fn acknowledge(&self, sequence: u64) {
        let mut output = self.output.lock().unwrap();
        if output.queue.front().is_some_and(|(s, _)| *s == sequence) {
            output.queue.pop_front();
            output.pending = false;
            output.send_next();
            self.drained.notify_all();
        }
    }

    pub fn write(&self, data: &[u8]) -> Result<(), String> {
        if data.len() > 64 * 1024 {
            return Err("Terminal input chunk exceeds 64 KiB".into());
        }
        if self.exited.load(Ordering::Acquire) {
            return Err("Agent already exited".into());
        }
        let mut writer = self.writer.lock().map_err(|e| e.to_string())?;
        writer
            .write_all(data)
            .and_then(|_| writer.flush())
            .map_err(|e| e.to_string())
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<(), String> {
        self.master
            .lock()
            .map_err(|e| e.to_string())?
            .resize(size(rows, cols)?)
            .map_err(|e| e.to_string())
    }

    pub fn bind(
        &self,
        key: Option<String>,
        session_id: Option<String>,
        title: Option<String>,
        project: Option<PathBuf>,
        verified: bool,
    ) {
        let mut info = self.info.lock().unwrap();
        info.chat_key = key;
        info.session_id = session_id;
        self.known_session.store(verified, Ordering::Release);
        if let Some(title) = title {
            info.title = title;
        }
        if let Some(project) = project {
            info.project = project;
        }
    }

    pub fn refresh_chat(&self, chat: &Chat) {
        let mut info = self.info.lock().unwrap();
        if info.agent == chat.agent
            && (info.chat_key.as_deref() == Some(&chat.key)
                || (info.session_id.as_deref() == Some(&chat.session_id)
                    && info.project == chat.project))
        {
            info.title = chat.title.clone();
            info.chat_key = Some(chat.key.clone());
        }
    }

    pub fn known_session(&self) -> bool {
        self.known_session.load(Ordering::Acquire)
    }

    pub fn mark_unknown(&self) {
        self.known_session.store(false, Ordering::Release);
    }

    fn close_output(&self) {
        self.closed.store(true, Ordering::Release);
        let mut output = self.output.lock().unwrap();
        output.channel = None;
        output.queue.clear();
        self.drained.notify_all();
    }

    pub fn stop(&self) -> Result<(), String> {
        if self.exited.load(Ordering::Acquire) {
            return Ok(());
        }
        if cfg!(windows) {
            // Raw-mode agents receive real keyboard interrupts, not TerminateProcess.
            return self.write(b"\x03\x03");
        }
        let tokens = processes::stop_tree(self.pid, self.started)?;
        *self.descendants.lock().map_err(|e| e.to_string())? = tokens;
        Ok(())
    }
}

fn size(rows: u16, cols: u16) -> Result<PtySize, String> {
    if !(2..=1000).contains(&rows) || !(2..=1000).contains(&cols) {
        return Err("Terminal dimensions must be between 2 and 1000".into());
    }
    Ok(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })
}

#[derive(Default)]
pub struct Terminals {
    sessions: Mutex<HashMap<String, Arc<Terminal>>>,
    pub closing: AtomicBool,
}

impl Terminals {
    pub fn list(&self) -> Vec<TerminalInfo> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .map(|t| t.info())
            .collect()
    }
    pub fn get(&self, id: &str) -> Result<Arc<Terminal>, String> {
        self.sessions
            .lock()
            .map_err(|e| e.to_string())?
            .get(id)
            .cloned()
            .ok_or_else(|| "Terminal no longer exists".into())
    }
    pub fn insert(&self, terminal: Arc<Terminal>) {
        let id = terminal.info.lock().unwrap().id.clone();
        self.sessions.lock().unwrap().insert(id, terminal);
    }
    pub fn forget(&self, id: &str) -> Result<(), String> {
        let mut sessions = self.sessions.lock().map_err(|e| e.to_string())?;
        if sessions.get(id).is_some_and(|t| t.running()) {
            return Err("Stop the agent before closing its terminal".into());
        }
        if let Some(terminal) = sessions.remove(id) {
            terminal.close_output();
        }
        Ok(())
    }
    pub fn owned_pids(&self) -> HashSet<u32> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .filter(|t| !t.exited.load(Ordering::Acquire))
            .map(|t| t.pid)
            .collect()
    }
    pub fn any_running(&self) -> bool {
        self.sessions.lock().unwrap().values().any(|t| t.running())
    }
    pub fn stop_all(&self) -> Result<(), String> {
        let sessions: Vec<_> = self
            .sessions
            .lock()
            .map_err(|e| e.to_string())?
            .values()
            .cloned()
            .collect();
        let mut errors = Vec::new();
        for terminal in &sessions {
            if let Err(error) = terminal.stop() {
                errors.push(error);
            }
        }
        let start = Instant::now();
        while sessions.iter().any(|t| t.running()) {
            if start.elapsed() >= Duration::from_secs(5) {
                return Err(format!("Some agents or tools are still running. App stays open; no force-kill sent. Exit them manually, then retry. {}", errors.join(" ")));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }
}

pub fn command(
    agent: Agent,
    project: &std::path::Path,
    resume: Option<(&str, &std::path::Path)>,
    new_id: &str,
    resume_token: &str,
    profile_args: &[String],
) -> Result<CommandBuilder, String> {
    crate::profiles::validate_args(agent, profile_args)?;
    let executable = processes::executable(agent)?;
    let mut command = CommandBuilder::new(executable);
    command.cwd(project);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env(
        "PATH",
        std::env::join_paths(processes::search_path()).map_err(|e| e.to_string())?,
    );
    command.env_remove("CLAUDECODE");
    command.env_remove("OSC7577_TOKEN");
    if agent == Agent::Pi {
        command.env("OSC7577_TOKEN", resume_token);
    }
    append_arguments(&mut command, agent, resume, new_id, profile_args);
    Ok(command)
}

fn append_arguments(
    command: &mut CommandBuilder,
    agent: Agent,
    resume: Option<(&str, &std::path::Path)>,
    new_id: &str,
    profile_args: &[String],
) {
    command.args(profile_args);
    if let Some((id, path)) = resume {
        match agent {
            Agent::Claude => {
                command.arg("--resume");
                command.arg(id);
            }
            Agent::Pi => {
                command.arg("--session");
                command.arg(path);
            }
        }
    } else if agent == Agent::Claude {
        command.arg("--session-id");
        command.arg(new_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_arguments_are_literal_and_preserved_on_resume() {
        let args = vec![
            "--model".into(),
            "opus".into(),
            "--append-system-prompt".into(),
            "Use $HOME; $(touch nope)".into(),
        ];
        for agent in [Agent::Claude, Agent::Pi] {
            for resume in [
                None,
                Some((
                    "saved-id",
                    std::path::Path::new("/project with spaces/session.jsonl"),
                )),
            ] {
                let mut command = CommandBuilder::new("fake-agent");
                append_arguments(&mut command, agent, resume, "new-id", &args);
                let argv: Vec<_> = command
                    .get_argv()
                    .iter()
                    .map(|arg| arg.to_string_lossy().to_string())
                    .collect();
                assert_eq!(&argv[1..5], args.as_slice());
                match (agent, resume) {
                    (Agent::Claude, None) => assert_eq!(&argv[5..], ["--session-id", "new-id"]),
                    (Agent::Claude, Some(_)) => assert_eq!(&argv[5..], ["--resume", "saved-id"]),
                    (Agent::Pi, None) => assert_eq!(argv.len(), 5),
                    (Agent::Pi, Some(_)) => assert_eq!(
                        &argv[5..],
                        ["--session", "/project with spaces/session.jsonl"]
                    ),
                }
            }
        }
    }

    #[test]
    fn validates_terminal_dimensions() {
        assert!(size(0, 80).is_err());
        assert!(size(24, 1001).is_err());
        assert_eq!(size(24, 80).unwrap().cols, 80);
    }

    #[test]
    fn exit_event_waits_for_eof_and_queued_output() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let channel = Channel::new(move |body| {
            let tauri::ipc::InvokeResponseBody::Json(json) = body else {
                panic!("expected JSON")
            };
            sender
                .send(serde_json::from_str::<serde_json::Value>(&json).unwrap())
                .unwrap();
            Ok(())
        });
        let mut output = Output {
            channel: Some(channel),
            exit_code: Some(0),
            ..Output::default()
        };
        output.send_next();
        assert!(receiver.try_recv().is_err());
        output.eof = true;
        output.queue.push_back((1, b"last output".to_vec()));
        output.send_next();
        assert_eq!(receiver.recv().unwrap()["type"], "data");
        output.queue.pop_front();
        output.pending = false;
        output.send_next();
        assert_eq!(receiver.recv().unwrap()["type"], "exit");
        output.send_next();
        assert!(receiver.try_recv().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn real_pty_round_trip_resize_and_graceful_stop() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake agent.sh");
        std::fs::write(&script, "#!/bin/sh\ntrap 'exit 0' TERM\nprintf 'ready\\n'\nwhile IFS= read -r line; do printf 'reply:%s\\n' \"$line\"; done\n").unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.arg(script);
        command.cwd(dir.path());
        let info = TerminalInfo {
            id: "test".into(),
            agent: Agent::Pi,
            project: dir.path().to_owned(),
            title: "Fake agent".into(),
            chat_key: None,
            session_id: None,
            resume_token: String::new(),
            profile: None,
            running: false,
        };
        let received = Arc::new(Mutex::new(Vec::new()));
        let capture = Arc::clone(&received);
        let channel = Channel::new(move |body| {
            let bytes = match body {
                tauri::ipc::InvokeResponseBody::Json(json) => json.into_bytes(),
                tauri::ipc::InvokeResponseBody::Raw(bytes) => bytes,
            };
            capture.lock().unwrap().push(bytes);
            Ok(())
        });
        let terminal = Terminal::spawn(info, command, 24, 80, channel).unwrap();
        terminal.resize(30, 100).unwrap();
        assert!(terminal.write(&vec![0; 65537]).is_err());
        terminal.write(b"hello with spaces\r").unwrap();
        let start = Instant::now();
        let mut all = Vec::new();
        while start.elapsed() < Duration::from_secs(5) {
            let messages: Vec<_> = received.lock().unwrap().drain(..).collect();
            for bytes in messages {
                let event: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if event["type"] == "data" {
                    all.extend(
                        event["data"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|b| b.as_u64().unwrap() as u8),
                    );
                    terminal.acknowledge(event["sequence"].as_u64().unwrap());
                }
            }
            if String::from_utf8_lossy(&all).contains("reply:hello with spaces") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let got_reply = String::from_utf8_lossy(&all).contains("reply:hello with spaces");
        terminal.stop().unwrap();
        let start = Instant::now();
        while terminal.running() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(!terminal.running());
        assert!(got_reply);
    }

    #[cfg(unix)]
    fn fake(
        script: &str,
    ) -> (
        tempfile::TempDir,
        Arc<Terminal>,
        std::sync::mpsc::Receiver<serde_json::Value>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fake agent.sh");
        std::fs::write(&path, script).unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.arg(path);
        command.cwd(dir.path());
        let info = TerminalInfo {
            id: "fake".into(),
            agent: Agent::Pi,
            project: dir.path().to_owned(),
            title: "Fake agent".into(),
            chat_key: None,
            session_id: None,
            resume_token: String::new(),
            profile: None,
            running: false,
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        let channel = Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(json) = body {
                let _ = sender.send(serde_json::from_str(&json).unwrap());
            }
            Ok(())
        });
        let terminal = Terminal::spawn(info, command, 24, 80, channel).unwrap();
        (dir, terminal, receiver)
    }

    #[cfg(unix)]
    #[test]
    fn output_backpressure_preserves_large_output_through_exit() {
        let (_dir, terminal, received) = fake("i=0; while [ $i -lt 20000 ]; do printf 'abcdefghijklmnop\\n'; i=$((i+1)); done; printf 'FINAL-MARKER\\n'\n");
        std::thread::sleep(Duration::from_millis(100));
        assert!(terminal.output.lock().unwrap().queue.len() <= 8);
        let start = Instant::now();
        let mut all = Vec::new();
        let mut exited = false;
        while start.elapsed() < Duration::from_secs(10) {
            let Ok(event) = received.recv_timeout(Duration::from_millis(100)) else {
                continue;
            };
            if event["type"] == "data" {
                let sequence = event["sequence"].as_u64().unwrap();
                terminal.acknowledge(sequence + 1000);
                assert_eq!(
                    terminal.output.lock().unwrap().queue.front().unwrap().0,
                    sequence
                );
                all.extend(
                    event["data"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|b| b.as_u64().unwrap() as u8),
                );
                terminal.acknowledge(sequence);
            } else if event["type"] == "exit" {
                exited = true;
                break;
            }
        }
        if terminal.running() {
            terminal.stop().unwrap();
        }
        assert!(exited);
        assert_eq!(all.iter().filter(|b| **b == b'\n').count(), 20001);
        assert!(String::from_utf8_lossy(&all).ends_with("FINAL-MARKER\r\n"));
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_timeout_does_not_force_kill_or_forget_agent() {
        let (_dir, terminal, received) = fake("trap '' TERM; printf 'ready\\n'; while IFS= read -r line; do [ \"$line\" = '__test_quit__' ] && exit 0; done\n");
        let event = received.recv_timeout(Duration::from_secs(3)).unwrap();
        terminal.acknowledge(event["sequence"].as_u64().unwrap());
        let terminals = Terminals::default();
        terminals.insert(Arc::clone(&terminal));
        let result = terminals.stop_all();
        let still_running = terminals.any_running();
        let refused_forget = terminals.forget("fake").is_err();
        terminal.write(b"__test_quit__\r").unwrap();
        let start = Instant::now();
        while terminal.running() && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(result.is_err());
        assert!(still_running);
        assert!(refused_forget);
        assert!(!terminal.running());
        terminals.forget("fake").unwrap();
    }
}
