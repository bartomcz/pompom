use crate::{
    runner::{Run, Runners},
    sessions::Provider,
};
use chrono::{DateTime, Datelike, Days, Duration, Local, LocalResult, NaiveTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    thread,
    time::Duration as Sleep,
};
use uuid::Uuid;

const MAX_TASKS: usize = 100;
const MAX_STORE: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Schedule {
    Interval { minutes: u32 },
    Calendar { time: String, days: Vec<u32> },
}

impl Schedule {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Interval { minutes } if (1..=525_600).contains(minutes) => Ok(()),
            Self::Calendar { time, days } if time.len() == 5
                && NaiveTime::parse_from_str(time, "%H:%M").is_ok()
                && !days.is_empty() && days.len() <= 7
                && days.iter().all(|day| (1..=7).contains(day))
                && days.iter().collect::<HashSet<_>>().len() == days.len() => Ok(()),
            _ => Err("Choose an interval of 1–525600 minutes, or HH:MM and at least one unique weekday (Monday=1).".into()),
        }
    }
}

fn first_occurrence<T: Ord>(value: LocalResult<T>) -> Option<T> {
    match value {
        LocalResult::Single(value) => Some(value),
        LocalResult::Ambiguous(first, second) => Some(first.min(second)),
        LocalResult::None => None,
    }
}

fn next_after<Tz: TimeZone>(
    schedule: &Schedule,
    after: DateTime<Tz>,
) -> Result<DateTime<Tz>, String> {
    schedule.validate()?;
    if let Schedule::Interval { minutes } = schedule {
        return after
            .checked_add_signed(Duration::minutes(i64::from(*minutes)))
            .ok_or("Next run is outside supported dates".into());
    }
    if let Schedule::Calendar { time, days } = schedule {
        let time = NaiveTime::parse_from_str(time, "%H:%M").map_err(|error| error.to_string())?;
        for offset in 0..=14 {
            let date = after
                .date_naive()
                .checked_add_days(Days::new(offset))
                .ok_or("Next run is outside supported dates")?;
            if days.contains(&date.weekday().number_from_monday()) {
                // Skip nonexistent DST times; use only the first occurrence of repeated times.
                if let Some(candidate) =
                    first_occurrence(after.timezone().from_local_datetime(&date.and_time(time)))
                {
                    if candidate > after {
                        return Ok(candidate);
                    }
                }
            }
        }
    }
    Err("Could not find the next scheduled time".into())
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Definition {
    name: String,
    provider: Provider,
    cwd: String,
    prompt: String,
    schedule: Schedule,
    enabled: bool,
}

impl Definition {
    fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() || self.name.len() > 120 || self.name.contains('\0') {
            return Err("Task name must contain 1–120 bytes and no NUL characters.".into());
        }
        if self.prompt.trim().is_empty() || self.prompt.len() > 32_768 || self.prompt.contains('\0')
        {
            return Err("Prompt must contain 1–32768 bytes and no NUL characters.".into());
        }
        if self.cwd.len() > 4096 || self.cwd.contains('\0') || !Path::new(&self.cwd).is_absolute() {
            return Err("Project folder must be an absolute path, at most 4096 bytes.".into());
        }
        self.schedule.validate()
    }

    fn next_run(&self, now: DateTime<Local>) -> Result<Option<DateTime<Utc>>, String> {
        if self.enabled {
            next_after(&self.schedule, now).map(|date| Some(date.with_timezone(&Utc)))
        } else {
            Ok(None)
        }
    }
}

#[derive(Deserialize)]
pub struct TaskInput {
    id: Option<String>,
    #[serde(flatten)]
    definition: Definition,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum RunStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct LastRun {
    status: RunStatus,
    started_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    exit_code: Option<i32>,
    output: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    id: String,
    #[serde(flatten)]
    definition: Definition,
    next_run: Option<DateTime<Utc>>,
    last_run: Option<LastRun>,
}

#[derive(Deserialize, Serialize)]
struct Document {
    version: u32,
    tasks: Vec<Task>,
}

struct State {
    tasks: Vec<Task>,
    running: HashMap<String, Run>,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    tasks: Vec<Task>,
    error: Option<String>,
    claude_available: bool,
    pi_available: bool,
    timezone: String,
}

pub struct Scheduler {
    state: Mutex<State>,
    directory: PathBuf,
    runners: Runners,
    stopping: AtomicBool,
    _lock: File,
}

impl Scheduler {
    pub fn open(home: &Path) -> Result<Arc<Self>, String> {
        Self::load(home.join(".pompom"), Runners::discover(home))
    }

    fn load(directory: PathBuf, runners: Runners) -> Result<Arc<Self>, String> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .map_err(|error| error.to_string())?;
        let owner = unsafe { libc::geteuid() };
        let metadata = fs::symlink_metadata(&directory).map_err(|error| error.to_string())?;
        if !metadata.is_dir() || metadata.uid() != owner || metadata.mode() & 0o022 != 0 {
            return Err("Unsafe task directory: use an owned, non-symlink ~/.pompom directory not writable by other users (chmod 700).".into());
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(directory.join("tasks.lock"))
            .map_err(|error| error.to_string())?;
        lock.try_lock().map_err(|_| {
            "Scheduling disabled: another Pompom instance owns the task store.".to_string()
        })?;
        let mut tasks = match File::open(directory.join("tasks.json")) {
            Ok(file) => {
                let metadata = file.metadata().map_err(|error| error.to_string())?;
                if !metadata.is_file() || metadata.uid() != owner || metadata.mode() & 0o022 != 0 {
                    return Err("Unsafe tasks.json: must be a regular file owned by you and not writable by other users (chmod 600).".into());
                }
                let mut bytes = vec![];
                file.take(MAX_STORE + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|error| error.to_string())?;
                if bytes.len() as u64 > MAX_STORE {
                    return Err("Task store is too large; not loading or overwriting it.".into());
                }
                let document: Document = serde_json::from_slice(&bytes).map_err(|error| {
                    format!("Cannot read tasks.json; file left untouched: {error}")
                })?;
                if document.version != 1 || document.tasks.len() > MAX_TASKS {
                    return Err(
                        "Unsupported task store version or too many tasks. File left untouched."
                            .into(),
                    );
                }
                document.tasks
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(error) => return Err(format!("Cannot read tasks.json: {error}")),
        };
        let original = tasks.clone();
        let now = Local::now();
        let mut ids = HashSet::new();
        for task in &mut tasks {
            task.definition.validate()?;
            if Uuid::parse_str(&task.id).is_err() || !ids.insert(task.id.clone()) {
                return Err("Invalid or duplicate task ID; file left untouched.".into());
            }
            task.next_run = task.definition.next_run(now)?;
            if let Some(last) = &mut task.last_run {
                if last.output.len() > 262_144 {
                    return Err("Task output exceeds its limit; file left untouched.".into());
                }
                if last.status == RunStatus::Running {
                    last.status = RunStatus::Interrupted;
                    last.finished_at = Some(now.with_timezone(&Utc));
                    last.output
                        .push_str("\n[Previous Pompom run ended unexpectedly; not retried]\n");
                }
            }
        }
        let scheduler = Arc::new(Self {
            state: Mutex::new(State {
                tasks,
                running: HashMap::new(),
                error: None,
            }),
            directory,
            runners,
            stopping: AtomicBool::new(false),
            _lock: lock,
        });
        if scheduler.lock()?.tasks != original {
            scheduler.persist(&scheduler.lock()?.tasks)?;
        }
        Ok(scheduler)
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>, String> {
        self.state
            .lock()
            .map_err(|_| "Scheduler state unavailable; restart Pompom.".into())
    }

    fn persist(&self, tasks: &[Task]) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&Document {
            version: 1,
            tasks: tasks.to_vec(),
        })
        .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > MAX_STORE {
            return Err("Task store exceeds 8 MiB; remove some tasks or output.".into());
        }
        let temporary = self.directory.join(format!("tasks-{}.tmp", Uuid::new_v4()));
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temporary, self.directory.join("tasks.json"))
        })();
        let _ = fs::remove_file(temporary);
        result.map_err(|error| format!("Cannot save tasks; scheduling paused: {error}"))
    }

    fn commit(&self, state: &mut State, tasks: Vec<Task>) -> Result<(), String> {
        self.persist(&tasks)?;
        state.tasks = tasks;
        state.error = None;
        Ok(())
    }

    pub fn snapshot(&self) -> Result<Snapshot, String> {
        let state = self.lock()?;
        let mut tasks = state.tasks.clone();
        for task in &mut tasks {
            if let (Some(run), Some(last)) = (state.running.get(&task.id), &mut task.last_run) {
                last.output = run.output();
            }
        }
        Ok(Snapshot {
            tasks,
            error: state.error.clone(),
            claude_available: self.runners.claude.is_some(),
            pi_available: self.runners.pi.is_some(),
            timezone: Local::now().format("%Z").to_string(),
        })
    }

    pub fn save(&self, mut input: TaskInput) -> Result<(), String> {
        input.definition.name = input.definition.name.trim().to_string();
        input.definition.validate()?;
        let cwd = Path::new(&input.definition.cwd);
        if !cwd.is_dir() {
            return Err("Project folder does not exist or is not a directory.".into());
        }
        input.definition.cwd = cwd
            .canonicalize()
            .map_err(|error| error.to_string())?
            .to_str()
            .ok_or("Project path must be valid UTF-8")?
            .to_string();
        let mut state = self.lock()?;
        let updating = input.id.is_some();
        let id = input.id.unwrap_or_else(|| Uuid::new_v4().to_string());
        if self.stopping.load(Ordering::Acquire) {
            return Err("Pompom is shutting down.".into());
        }
        if state.running.contains_key(&id) {
            return Err("Stop this task before editing it.".into());
        }
        let mut tasks = state.tasks.clone();
        let existing = tasks.iter().position(|task| task.id == id);
        if existing.is_none() && tasks.len() >= MAX_TASKS {
            return Err("At most 100 tasks are supported.".into());
        }
        if updating && existing.is_none() {
            return Err("Task not found; reload the task list.".into());
        }
        let next_run = input.definition.next_run(Local::now())?;
        if let Some(index) = existing {
            tasks[index].definition = input.definition;
            tasks[index].next_run = next_run;
        } else {
            tasks.push(Task {
                id,
                definition: input.definition,
                next_run,
                last_run: None,
            });
        }
        self.commit(&mut state, tasks)
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        let mut state = self.lock()?;
        if state.running.contains_key(id) {
            return Err("Stop this task before deleting it.".into());
        }
        let mut tasks = state.tasks.clone();
        let position = tasks
            .iter()
            .position(|task| task.id == id)
            .ok_or("Task not found")?;
        tasks.remove(position);
        self.commit(&mut state, tasks)
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        let mut state = self.lock()?;
        let mut tasks = state.tasks.clone();
        let task = tasks
            .iter_mut()
            .find(|task| task.id == id)
            .ok_or("Task not found")?;
        task.definition.enabled = enabled;
        task.next_run = task.definition.next_run(Local::now())?;
        self.commit(&mut state, tasks)
    }

    fn begin(&self, state: &mut State, id: &str) -> Result<(), String> {
        if self.stopping.load(Ordering::Acquire) {
            return Err("Pompom is shutting down.".into());
        }
        if state.running.contains_key(id) {
            return Err("This task is already running.".into());
        }
        let mut tasks = state.tasks.clone();
        let task = tasks
            .iter_mut()
            .find(|task| task.id == id)
            .ok_or("Task not found")?;
        task.last_run = Some(LastRun {
            status: RunStatus::Running,
            started_at: Utc::now(),
            finished_at: None,
            exit_code: None,
            output: String::new(),
        });
        let definition = task.definition.clone();
        self.commit(state, tasks)?;
        match Run::spawn(
            &self.runners,
            &definition.provider,
            &definition.cwd,
            &definition.name,
            &definition.prompt,
        ) {
            Ok(run) => {
                state.running.insert(id.to_string(), run);
                Ok(())
            }
            Err(error) => {
                let last = state
                    .tasks
                    .iter_mut()
                    .find(|task| task.id == id)
                    .and_then(|task| task.last_run.as_mut())
                    .expect("task just saved");
                last.status = RunStatus::Failed;
                last.finished_at = Some(Utc::now());
                last.output = error.clone();
                if let Err(save_error) = self.persist(&state.tasks) {
                    state.error = Some(save_error);
                }
                Err(error)
            }
        }
    }

    pub fn run_now(&self, id: &str) -> Result<(), String> {
        self.begin(&mut *self.lock()?, id)
    }

    pub fn stop_run(&self, id: &str) -> Result<(), String> {
        self.lock()?
            .running
            .get_mut(id)
            .ok_or("Task is not running")?
            .stop()
    }

    fn tick(&self, now: DateTime<Local>) -> Result<(), String> {
        let mut state = self.lock()?;
        let ids: Vec<_> = state.running.keys().cloned().collect();
        for id in ids {
            if let Some((code, succeeded, cancelled)) =
                state.running.get_mut(&id).expect("running task").poll()?
            {
                let run = state.running.remove(&id).expect("running task");
                let last = state
                    .tasks
                    .iter_mut()
                    .find(|task| task.id == id)
                    .and_then(|task| task.last_run.as_mut())
                    .expect("running task definition");
                last.status = if cancelled {
                    RunStatus::Cancelled
                } else if succeeded {
                    RunStatus::Succeeded
                } else {
                    RunStatus::Failed
                };
                last.exit_code = code;
                last.finished_at = Some(now.with_timezone(&Utc));
                last.output = run.output();
                self.persist(&state.tasks)?;
                state.error = None;
            }
        }
        if self.stopping.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut tasks = state.tasks.clone();
        let mut due = vec![];
        for task in &mut tasks {
            if !task.definition.enabled {
                continue;
            }
            if let Some(next) = task.next_run {
                if next <= now.with_timezone(&Utc) {
                    if now.with_timezone(&Utc) - next <= Duration::seconds(5)
                        && !state.running.contains_key(&task.id)
                    {
                        due.push(task.id.clone());
                    }
                    task.next_run = task.definition.next_run(now)?;
                } else if matches!(task.definition.schedule, Schedule::Calendar { .. }) {
                    // Re-evaluate future wall times when the Mac's timezone changes.
                    task.next_run = task.definition.next_run(now)?;
                }
            } else {
                task.next_run = task.definition.next_run(now)?;
            }
        }
        if tasks != state.tasks {
            self.commit(&mut state, tasks)?;
        }
        for id in due {
            if let Err(error) = self.begin(&mut state, &id) {
                state.error = Some(error);
            }
        }
        Ok(())
    }

    pub fn start(self: &Arc<Self>) {
        let scheduler = self.clone();
        thread::spawn(move || {
            while !scheduler.stopping.load(Ordering::Acquire) {
                if let Err(error) = scheduler.tick(Local::now()) {
                    if let Ok(mut state) = scheduler.lock() {
                        state.error = Some(error);
                    }
                }
                thread::sleep(Sleep::from_secs(1));
            }
        });
    }

    pub fn shutdown(&self) {
        self.stopping.store(true, Ordering::Release);
        if let Ok(mut state) = self.lock() {
            for run in state.running.values_mut() {
                let _ = run.stop();
            }
        }
        let deadline = std::time::Instant::now() + Sleep::from_secs(3);
        while std::time::Instant::now() < deadline {
            let _ = self.tick(Local::now());
            if self.lock().is_ok_and(|state| state.running.is_empty()) {
                break;
            }
            thread::sleep(Sleep::from_millis(50));
        }
        if let Ok(mut state) = self.lock() {
            let running = std::mem::take(&mut state.running);
            for (id, run) in running {
                let output = run.output();
                drop(run);
                if let Some(last) = state
                    .tasks
                    .iter_mut()
                    .find(|task| task.id == id)
                    .and_then(|task| task.last_run.as_mut())
                {
                    last.status = RunStatus::Cancelled;
                    last.finished_at = Some(Utc::now());
                    last.output = output;
                }
            }
            if let Err(error) = self.persist(&state.tasks) {
                eprintln!("Pompom: {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests;
