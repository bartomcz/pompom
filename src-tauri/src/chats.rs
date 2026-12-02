mod history;

use crate::{
    runner::{Run, Runners, SessionArgs},
    sessions::{self, Provider, Session},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const STORE_LIMIT: u64 = 8 * 1024 * 1024;

pub(super) fn limited_text(text: &str) -> String {
    if text.len() <= 65_536 {
        return text.into();
    }
    let mut end = 65_536;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[Text truncated in Pompom; full transcript stays with the agent]",
        &text[..end]
    )
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    id: String,
    role: Role,
    text: String,
    created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    Ready,
    Running,
    Failed,
    Cancelled,
    Interrupted,
    AwaitingTerminal,
    Terminal,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Owner {
    pid: u32,
    start: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Chat {
    id: String,
    provider: Provider,
    name: String,
    cwd: String,
    session_id: Option<String>,
    session_file: Option<PathBuf>,
    initialized: bool,
    status: Status,
    original_owner: Option<Owner>,
    messages: Vec<Message>,
    history_truncated: bool,
    error: Option<String>,
    updated_at: DateTime<Utc>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewChat {
    provider: Provider,
    name: String,
    cwd: String,
    trusted: bool,
}

#[derive(Deserialize, Serialize)]
struct Document {
    version: u32,
    chats: Vec<Chat>,
}

struct State {
    chats: Vec<Chat>,
    runs: HashMap<String, Run>,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    id: String,
    provider: Provider,
    name: String,
    cwd: String,
    status: Status,
    updated_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    chats: Vec<Summary>,
    error: Option<String>,
    claude_available: bool,
    pi_available: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Detail {
    #[serde(flatten)]
    chat: Chat,
    resume_command: Option<String>,
}

pub struct Chats {
    home: PathBuf,
    directory: PathBuf,
    claude_projects: PathBuf,
    runners: Runners,
    state: Mutex<State>,
    stopping: AtomicBool,
    _lock: File,
}

fn private_directory(path: &Path) -> Result<(), String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| error.to_string())?;
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o022 != 0
    {
        return Err("Chat directory must be owned by you, not a symlink, and not writable by other users (chmod 700).".into());
    }
    Ok(())
}

fn owner_alive(owner: &Owner) -> Result<bool, String> {
    let output = Command::new("/bin/ps")
        .args(["-p", &owner.pid.to_string(), "-o", "lstart="])
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() && !output.stderr.is_empty() {
        return Err("Cannot verify terminal ownership; refusing handoff.".into());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        == owner.start)
}

impl Chats {
    pub fn open(home: &Path) -> Result<Arc<Self>, String> {
        Self::load(home.to_path_buf(), Runners::discover(home))
    }

    fn load(home: PathBuf, runners: Runners) -> Result<Arc<Self>, String> {
        private_directory(&home.join(".pompom"))?;
        let directory = home.join(".pompom/chats");
        private_directory(&directory)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(directory.join("index.lock"))
            .map_err(|error| error.to_string())?;
        lock.try_lock()
            .map_err(|_| "Another Pompom instance owns chats; close it first.")?;
        let mut chats = match File::open(directory.join("index.json")) {
            Ok(file) => {
                let metadata = file.metadata().map_err(|error| error.to_string())?;
                if !metadata.is_file()
                    || metadata.uid() != unsafe { libc::geteuid() }
                    || metadata.mode() & 0o022 != 0
                {
                    return Err("Unsafe chat index permissions; file left untouched.".into());
                }
                let mut bytes = vec![];
                file.take(STORE_LIMIT + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|error| error.to_string())?;
                if bytes.len() as u64 > STORE_LIMIT {
                    return Err("Chat index exceeds 8 MiB; file left untouched.".into());
                }
                let document: Document = serde_json::from_slice(&bytes).map_err(|error| {
                    format!("Cannot read chat index; file left untouched: {error}")
                })?;
                if document.version != 1 || document.chats.len() > 50 {
                    return Err("Unsupported chat index; file left untouched.".into());
                }
                document.chats
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(error) => return Err(error.to_string()),
        };
        let mut ids = HashSet::new();
        let mut recovered = false;
        for chat in &mut chats {
            if Uuid::parse_str(&chat.id).is_err()
                || !ids.insert(chat.id.clone())
                || chat.name.trim().is_empty()
                || chat.name.len() > 120
                || chat.name.contains('\0')
                || !Path::new(&chat.cwd).is_absolute()
                || chat.cwd.len() > 4096
                || chat.cwd.contains('\0')
                || chat.messages.len() > 200
                || chat
                    .messages
                    .iter()
                    .any(|message| message.text.len() > 262_144)
            {
                return Err("Invalid chat data; index left untouched.".into());
            }
            if chat.provider == Provider::Claude
                && chat
                    .session_id
                    .as_deref()
                    .is_none_or(|id| Uuid::parse_str(id).is_err())
            {
                return Err("Invalid Claude session ID; index left untouched.".into());
            }
            if chat.provider == Provider::Pi
                && chat
                    .session_file
                    .as_ref()
                    .is_none_or(|path| !path.is_absolute())
            {
                return Err("Missing Pi session path; index left untouched.".into());
            }
            if chat.status == Status::Running {
                chat.status = Status::Interrupted;
                chat.error = Some("Pompom exited during this turn. It was not retried. Check for remaining agent processes before sending again.".into());
                recovered = true;
            }
        }
        let claude_projects = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".claude"))
            .join("projects");
        let service = Arc::new(Self {
            home,
            directory,
            claude_projects,
            runners,
            state: Mutex::new(State {
                chats,
                runs: HashMap::new(),
                error: None,
            }),
            stopping: AtomicBool::new(false),
            _lock: lock,
        });
        if recovered {
            service.persist(&service.lock()?.chats)?;
        }
        Ok(service)
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>, String> {
        self.state
            .lock()
            .map_err(|_| "Chat state unavailable; restart Pompom.".into())
    }

    fn persist(&self, chats: &[Chat]) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&Document {
            version: 1,
            chats: chats.to_vec(),
        })
        .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > STORE_LIMIT {
            return Err(
                "Chat index exceeds 8 MiB. Delete an idle chat before sending more messages."
                    .into(),
            );
        }
        let temporary = self.directory.join(format!("index-{}.tmp", Uuid::new_v4()));
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temporary, self.directory.join("index.json"))
        })();
        let _ = fs::remove_file(temporary);
        result.map_err(|error| format!("Cannot save chat: {error}"))
    }

    fn commit(&self, state: &mut State, chats: Vec<Chat>) -> Result<(), String> {
        self.persist(&chats)?;
        state.chats = chats;
        state.error = None;
        Ok(())
    }

    pub fn snapshot(&self) -> Result<Snapshot, String> {
        let state = self.lock()?;
        Ok(Snapshot {
            chats: state
                .chats
                .iter()
                .map(|chat| Summary {
                    id: chat.id.clone(),
                    provider: chat.provider.clone(),
                    name: chat.name.clone(),
                    cwd: chat.cwd.clone(),
                    status: chat.status.clone(),
                    updated_at: chat.updated_at,
                })
                .collect(),
            error: state.error.clone(),
            claude_available: self.runners.claude.is_some(),
            pi_available: self.runners.pi.is_some(),
        })
    }

    fn terminal_command(&self, chat: &Chat) -> Result<String, String> {
        if !chat.initialized {
            return Err("Complete a persisted turn first.".into());
        }
        let executable = self
            .runners
            .executable(&chat.provider)?
            .to_str()
            .ok_or("CLI path is not UTF-8")?;
        let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
        let arguments = match chat.provider {
            Provider::Pi => format!(
                "--session {}",
                quote(
                    chat.session_file
                        .as_ref()
                        .and_then(|path| path.to_str())
                        .ok_or("Missing Pi session path")?
                )
            ),
            Provider::Claude => format!(
                "--resume {}",
                quote(
                    chat.session_id
                        .as_deref()
                        .ok_or("Missing Claude session ID")?
                )
            ),
        };
        Ok(format!(
            "cd -- {} && {} {arguments}",
            quote(&chat.cwd),
            quote(executable)
        ))
    }

    pub fn detail(&self, id: &str) -> Result<Detail, String> {
        let state = self.lock()?;
        let chat = state
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .ok_or("Chat not found")?
            .clone();
        let resume_command = self.terminal_command(&chat).ok();
        Ok(Detail {
            chat,
            resume_command,
        })
    }

    pub fn create(&self, input: NewChat) -> Result<String, String> {
        if !input.trusted {
            return Err(
                "Confirm that you trust this project and prompt before creating a chat.".into(),
            );
        }
        let name = input.name.trim();
        if name.is_empty()
            || name.len() > 120
            || name.contains('\0')
            || !Path::new(&input.cwd).is_absolute()
            || input.cwd.len() > 4096
            || input.cwd.contains('\0')
            || !Path::new(&input.cwd).is_dir()
        {
            return Err(
                "Choose a name (1–120 bytes) and an existing absolute project folder.".into(),
            );
        }
        let cwd = fs::canonicalize(&input.cwd)
            .map_err(|error| error.to_string())?
            .to_str()
            .ok_or("Project path must be UTF-8")?
            .to_string();
        let id = Uuid::new_v4().to_string();
        let session_file = if input.provider == Provider::Pi {
            Some(self.directory.join(format!("{id}.pi.jsonl")))
        } else {
            None
        };
        let session_id = if input.provider == Provider::Claude {
            Some(Uuid::new_v4().to_string())
        } else {
            None
        };
        let chat = Chat {
            id: id.clone(),
            provider: input.provider,
            name: name.into(),
            cwd,
            session_id,
            session_file,
            initialized: false,
            status: Status::Ready,
            original_owner: None,
            messages: vec![],
            history_truncated: false,
            error: None,
            updated_at: Utc::now(),
        };
        let mut state = self.lock()?;
        if state.chats.len() >= 50 {
            return Err("At most 50 chats are supported. Delete an idle chat first.".into());
        }
        let mut chats = state.chats.clone();
        chats.push(chat);
        self.commit(&mut state, chats)?;
        Ok(id)
    }

    pub fn import_session(&self, session_key: &str) -> Result<String, String> {
        let session = sessions::scan_at(&self.home)?
            .sessions
            .into_iter()
            .find(|session| session.id == session_key)
            .ok_or("Session is no longer listed. Select it before exiting the terminal agent.")?;
        self.prepare_handoff(session)
    }

    fn prepare_handoff(&self, session: Session) -> Result<String, String> {
        if !session.can_continue {
            return Err("Update/install Pompom hooks, then /reload Pi or restart Claude so its session ID/path is known.".into());
        }
        let session_id = session.session_id.ok_or("Session has no resumable ID")?;
        if session.provider == Provider::Claude && Uuid::parse_str(&session_id).is_err() {
            return Err("Invalid Claude session ID".into());
        }
        if !Path::new(&session.cwd).is_absolute() || session.cwd.contains('\0') {
            return Err("Missing absolute project path".into());
        }
        let mut state = self.lock()?;
        if let Some(chat) = state.chats.iter().find(|chat| {
            chat.provider == session.provider
                && (chat.session_id.as_deref() == Some(&session_id)
                    || session.session_file.as_ref().is_some_and(|file| {
                        chat.session_file.as_ref() == Some(&PathBuf::from(file))
                    }))
        }) {
            return Ok(chat.id.clone());
        }
        if state.chats.len() >= 50 {
            return Err("At most 50 chats are supported. Delete an idle chat first.".into());
        }
        let id = Uuid::new_v4().to_string();
        let name = if session.name.is_empty() {
            "Continued session".into()
        } else {
            session.name.chars().take(80).collect()
        };
        let chat = Chat {
            id: id.clone(),
            provider: session.provider,
            name,
            cwd: session.cwd,
            session_id: Some(session_id),
            session_file: session.session_file.map(PathBuf::from),
            initialized: true,
            status: Status::AwaitingTerminal,
            original_owner: Some(Owner {
                pid: session.pid,
                start: session.process_start,
            }),
            messages: vec![],
            history_truncated: false,
            error: None,
            updated_at: Utc::now(),
        };
        let mut chats = state.chats.clone();
        chats.push(chat);
        self.commit(&mut state, chats)?;
        Ok(id)
    }

    fn ensure_terminal_closed(&self, chat: &Chat) -> Result<(), String> {
        if let Some(owner) = &chat.original_owner {
            if owner_alive(owner)? {
                return Err("Exit the original terminal agent before Pompom takes control. Its process is still running.".into());
            }
        }
        for session in sessions::scan_at(&self.home)?.sessions {
            if session.provider == chat.provider
                && (session.session_id.is_some() && session.session_id == chat.session_id
                    || session.session_file.as_ref().is_some_and(|file| {
                        chat.session_file.as_ref() == Some(&PathBuf::from(file))
                    }))
            {
                return Err(
                    "This conversation is still open in another agent process. Exit it first."
                        .into(),
                );
            }
        }
        Ok(())
    }

    fn find_claude_file(&self, id: &str) -> Option<PathBuf> {
        fs::read_dir(&self.claude_projects)
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| entry.path().join(format!("{id}.jsonl")))
            .find(|path| path.is_file())
    }

    fn refresh_reference(&self, chat: &mut Chat) -> Result<(), String> {
        if chat.provider == Provider::Claude {
            if chat
                .session_file
                .as_ref()
                .is_none_or(|path| !path.is_file())
            {
                chat.session_file = chat
                    .session_id
                    .as_deref()
                    .and_then(|id| self.find_claude_file(id));
            }
        } else if let Some(path) = &chat.session_file {
            if path.is_file() {
                let id = history::pi_id(path)?;
                if chat
                    .session_id
                    .as_ref()
                    .is_some_and(|expected| expected != &id)
                {
                    return Err(
                        "Pi transcript changed identity; refusing to switch conversations.".into(),
                    );
                }
                chat.session_id = Some(id);
            }
        }
        chat.initialized = chat.session_file.as_ref().is_some_and(|path| {
            path.is_file() && path.metadata().is_ok_and(|metadata| metadata.len() > 0)
        });
        Ok(())
    }

    pub fn take_control(&self, id: &str, trusted: bool) -> Result<(), String> {
        if !trusted {
            return Err("Confirm terminal agent exited and you trust this session/project.".into());
        }
        let mut state = self.lock()?;
        if state.runs.contains_key(id) {
            return Err("Stop the current turn first.".into());
        }
        let mut chats = state.chats.clone();
        let chat = chats
            .iter_mut()
            .find(|chat| chat.id == id)
            .ok_or("Chat not found")?;
        self.ensure_terminal_closed(chat)?;
        self.refresh_reference(chat)?;
        if !chat.initialized {
            return Err("No persisted conversation found. Update hooks or complete a terminal turn first; no new session was created.".into());
        }
        let path = chat
            .session_file
            .as_deref()
            .ok_or("Transcript path unavailable")?;
        let (messages, truncated) = history::import(
            &chat.provider,
            path,
            chat.session_id.as_deref().ok_or("Missing session ID")?,
        )?;
        chat.messages = messages;
        chat.history_truncated = truncated;
        chat.status = Status::Ready;
        chat.original_owner = None;
        chat.error = None;
        chat.updated_at = Utc::now();
        self.commit(&mut state, chats)
    }

    pub fn release_terminal(&self, id: &str) -> Result<String, String> {
        let mut state = self.lock()?;
        if state.runs.contains_key(id) {
            return Err("Wait for this turn to finish or Stop it before handing off.".into());
        }
        let mut chats = state.chats.clone();
        let chat = chats
            .iter_mut()
            .find(|chat| chat.id == id)
            .ok_or("Chat not found")?;
        if chat.status == Status::AwaitingTerminal {
            return Err("Complete the initial handoff first.".into());
        }
        let command = self.terminal_command(chat)?;
        chat.status = Status::Terminal;
        chat.updated_at = Utc::now();
        self.commit(&mut state, chats)?;
        Ok(command)
    }

    pub fn send(&self, id: &str, prompt: String) -> Result<(), String> {
        if prompt.trim().is_empty() || prompt.len() > 32_768 || prompt.contains('\0') {
            return Err("Message must contain 1–32768 bytes and no NUL characters.".into());
        }
        let mut state = self.lock()?;
        if self.stopping.load(Ordering::Acquire) {
            return Err("Pompom is shutting down.".into());
        }
        if state.runs.contains_key(id) {
            return Err("This chat already has a running turn.".into());
        }
        let mut chats = state.chats.clone();
        let chat = chats
            .iter_mut()
            .find(|chat| chat.id == id)
            .ok_or("Chat not found")?;
        if matches!(chat.status, Status::AwaitingTerminal | Status::Terminal) {
            return Err("Take control from the terminal before sending.".into());
        }
        self.ensure_terminal_closed(chat)?;
        let was_initialized = chat.initialized;
        self.refresh_reference(chat)?;
        if was_initialized && !chat.initialized
            || !chat.initialized
                && chat
                    .messages
                    .iter()
                    .any(|message| matches!(message.role, Role::Assistant))
        {
            return Err(
                "Persisted session is missing; refusing to silently start a new conversation."
                    .into(),
            );
        }
        chat.messages.push(Message {
            id: Uuid::new_v4().to_string(),
            role: Role::User,
            text: prompt.clone(),
            created_at: Utc::now(),
        });
        if chat.messages.len() > 200 {
            chat.messages.drain(..chat.messages.len() - 200);
            chat.history_truncated = true;
        }
        chat.status = Status::Running;
        chat.error = None;
        chat.updated_at = Utc::now();
        let spec = chat.clone();
        self.commit(&mut state, chats)?;
        let session = match spec.provider {
            Provider::Pi => SessionArgs::Pi {
                file: spec
                    .session_file
                    .as_deref()
                    .ok_or("Missing Pi session path")?,
            },
            Provider::Claude => SessionArgs::Claude {
                id: spec
                    .session_id
                    .as_deref()
                    .ok_or("Missing Claude session ID")?,
                resume: spec.initialized,
            },
        };
        match Run::spawn_session(
            &self.runners,
            &spec.provider,
            &spec.cwd,
            &spec.name,
            &prompt,
            Some(session),
        ) {
            Ok(run) => {
                state.runs.insert(id.into(), run);
                Ok(())
            }
            Err(error) => {
                let chat = state
                    .chats
                    .iter_mut()
                    .find(|chat| chat.id == id)
                    .expect("chat just saved");
                chat.status = Status::Failed;
                chat.error = Some(error.clone());
                if let Err(save_error) = self.persist(&state.chats) {
                    state.error = Some(save_error);
                }
                Err(error)
            }
        }
    }

    pub fn stop(&self, id: &str) -> Result<(), String> {
        self.lock()?
            .runs
            .get_mut(id)
            .ok_or("Chat is not running")?
            .stop()
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        let mut state = self.lock()?;
        if state.runs.contains_key(id) {
            return Err("Stop the current turn before deleting.".into());
        }
        let mut chats = state.chats.clone();
        let index = chats
            .iter()
            .position(|chat| chat.id == id)
            .ok_or("Chat not found")?;
        chats.remove(index);
        self.commit(&mut state, chats)
    }

    fn tick(&self) -> Result<(), String> {
        let mut state = self.lock()?;
        let ids: Vec<_> = state.runs.keys().cloned().collect();
        for id in ids {
            if let Some((code, succeeded, cancelled)) =
                state.runs.get_mut(&id).expect("owned run").poll()?
            {
                let run = state.runs.remove(&id).expect("owned run");
                let chat = state
                    .chats
                    .iter_mut()
                    .find(|chat| chat.id == id)
                    .expect("owned chat");
                let answer = limited_text(&run.stdout());
                if !answer.trim().is_empty() {
                    chat.messages.push(Message {
                        id: Uuid::new_v4().to_string(),
                        role: Role::Assistant,
                        text: answer,
                        created_at: Utc::now(),
                    });
                }
                if chat.messages.len() > 200 {
                    chat.messages.drain(..chat.messages.len() - 200);
                    chat.history_truncated = true;
                }
                chat.status = if cancelled {
                    Status::Cancelled
                } else if succeeded {
                    Status::Ready
                } else {
                    Status::Failed
                };
                chat.error = if cancelled {
                    Some("Turn stopped. File changes are not undone.".into())
                } else if !succeeded {
                    Some(limited_text(&format!(
                        "Agent exited with code {code:?}.\n{}",
                        run.output()
                    )))
                } else {
                    None
                };
                if let Err(error) = self.refresh_reference(chat) {
                    chat.error = Some(error);
                    chat.status = Status::Failed;
                }
                if succeeded && !chat.initialized {
                    chat.error = Some("Agent did not create a persisted transcript. Fix CLI persistence before continuing this conversation.".into());
                    chat.status = Status::Failed;
                }
                chat.updated_at = Utc::now();
                self.persist(&state.chats)?;
                state.error = None;
            }
        }
        Ok(())
    }

    pub fn start(self: &Arc<Self>) {
        let service = self.clone();
        thread::spawn(move || {
            while !service.stopping.load(Ordering::Acquire) {
                if let Err(error) = service.tick() {
                    if let Ok(mut state) = service.lock() {
                        state.error = Some(error);
                    }
                }
                thread::sleep(Duration::from_millis(250));
            }
        });
    }

    pub fn shutdown(&self) {
        self.stopping.store(true, Ordering::Release);
        if let Ok(mut state) = self.lock() {
            for run in state.runs.values_mut() {
                let _ = run.stop();
            }
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let _ = self.tick();
            if self.lock().is_ok_and(|state| state.runs.is_empty()) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        if let Ok(mut state) = self.lock() {
            let runs = std::mem::take(&mut state.runs);
            for (id, run) in runs {
                drop(run);
                if let Some(chat) = state.chats.iter_mut().find(|chat| chat.id == id) {
                    chat.status = Status::Cancelled;
                    chat.error =
                        Some("Pompom closed during this turn. File changes are not undone.".into());
                }
            }
            if let Err(error) = self.persist(&state.chats) {
                eprintln!("Pompom chats: {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests;
