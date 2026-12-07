#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod history;
mod processes;
mod profiles;
mod terminal;

use history::{Agent, Chat, History};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{atomic::Ordering, Arc, Mutex},
    time::Duration,
};
use tauri::{ipc::Channel, Emitter, Manager};
use terminal::{Terminal, TerminalEvent, TerminalInfo, Terminals};

struct AppState {
    history: Mutex<History>,
    chats: Mutex<Vec<Chat>>,
    roots: Vec<(Agent, PathBuf)>,
    root_warnings: Vec<String>,
    profiles: profiles::Store,
    pending_takeovers: Mutex<HashMap<String, Vec<processes::ProcessToken>>>,
    terminals: Terminals,
    operations: Mutex<()>,
}

impl AppState {
    fn busy(&self) -> bool {
        self.terminals.any_running() || self.operations.try_lock().is_err()
    }

    fn sync_claude(&self, chats: &[Chat]) {
        let owned: Vec<_> = self
            .terminals
            .list()
            .into_iter()
            .filter(|t| t.running && t.agent == Agent::Claude)
            .collect();
        if owned.is_empty() {
            return;
        }
        let registry = processes::claude_registry();
        for info in owned {
            let Ok(terminal) = self.terminals.get(&info.id) else {
                continue;
            };
            terminal.mark_unknown();
            if let Some(id) = registry
                .iter()
                .find_map(|entry| processes::registry_session(entry, terminal.pid))
            {
                let chat = chats
                    .iter()
                    .find(|c| c.agent == Agent::Claude && c.session_id == id);
                terminal.bind(
                    chat.map(|c| c.key.clone()),
                    Some(id.to_owned()),
                    chat.map(|c| c.title.clone()),
                    chat.map(|c| c.project.clone()),
                    true,
                );
            }
        }
    }

    fn chat(&self, key: &str) -> Result<Chat, String> {
        let chats = self.chats.lock().map_err(|e| e.to_string())?;
        let chat = chats
            .iter()
            .find(|c| c.key == key)
            .ok_or("Conversation no longer available; refresh the list")?;
        let meta = std::fs::metadata(&chat.path).map_err(|e| e.to_string())?;
        history::parse_file(
            chat.agent,
            &chat.path,
            meta.modified().map_err(|e| e.to_string())?,
        )
    }
}

type State = Arc<AppState>;

fn local_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("Command only available to the main window".into())
    }
}

async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|e| e.to_string())?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Overview {
    chats: Vec<Chat>,
    warnings: Vec<String>,
    terminals: Vec<TerminalInfo>,
    claude_available: bool,
    pi_available: bool,
}

#[tauri::command]
async fn overview(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
) -> Result<Overview, String> {
    local_window(&window)?;
    let state = state.inner().clone();
    blocking(move || {
        let mut catalog = state
            .history
            .lock()
            .map_err(|e| e.to_string())?
            .scan(&state.roots);
        catalog.warnings.extend(state.root_warnings.clone());
        state.sync_claude(&catalog.chats);
        for info in state.terminals.list() {
            if let Ok(terminal) = state.terminals.get(&info.id) {
                for chat in &catalog.chats {
                    terminal.refresh_chat(chat);
                }
                let info = terminal.info();
                if let (Some(id), Some(profile)) = (&info.session_id, &info.profile) {
                    if let Err(error) = state.profiles.remember(id, profile) {
                        catalog
                            .warnings
                            .push(format!("Cannot save chat profile: {error}"));
                    }
                }
            }
        }
        *state.chats.lock().map_err(|e| e.to_string())? = catalog.chats.clone();
        Ok(Overview {
            chats: catalog.chats,
            warnings: catalog.warnings,
            terminals: state.terminals.list(),
            claude_available: processes::executable(Agent::Claude).is_ok(),
            pi_available: processes::executable(Agent::Pi).is_ok(),
        })
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenRequest {
    key: Option<String>,
    profile_id: Option<String>,
    project: Option<PathBuf>,
    rows: u16,
    cols: u16,
    resume_token: String,
}

#[derive(Serialize)]
struct OpenResult {
    terminal: Option<TerminalInfo>,
    conflicts: Vec<processes::Conflict>,
}

#[tauri::command]
async fn open_terminal(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
    request: OpenRequest,
    output: Channel<TerminalEvent>,
) -> Result<OpenResult, String> {
    local_window(&window)?;
    let state = state.inner().clone();
    blocking(move || {
        let _operation = state.operations.lock().map_err(|e| e.to_string())?;
        if state.terminals.closing.load(Ordering::Acquire) {
            return Err("App shutdown is in progress".into());
        }
        if request.resume_token.len() < 16 || request.resume_token.len() > 128 {
            return Err("Invalid terminal token".into());
        }
        let chat = request
            .key
            .as_deref()
            .map(|key| state.chat(key))
            .transpose()?;
        if let Some(chat) = &chat {
            let mut pending = state.pending_takeovers.lock().map_err(|e| e.to_string())?;
            if pending.get(&chat.key).is_some_and(|tokens| processes::tokens_alive(tokens)) {
                return Err("Previous takeover is still stopping agent tools. Close those processes manually before resuming.".into());
            }
            pending.remove(&chat.key);
            drop(pending);
            state.sync_claude(&state.chats.lock().map_err(|e| e.to_string())?.clone());
            if let Some(existing) = state
                .terminals
                .list()
                .into_iter()
                .find(|t| t.running && t.chat_key.as_deref() == Some(&chat.key))
            {
                return Ok(OpenResult {
                    terminal: Some(existing),
                    conflicts: Vec::new(),
                });
            }
            let mut conflicts = processes::conflicts(chat, &state.terminals.owned_pids());
            for info in state.terminals.list().into_iter().filter(|t| {
                t.running
                    && t.agent == chat.agent
                    && chat.project.canonicalize().ok().as_ref() == Some(&t.project)
            }) {
                let terminal = state.terminals.get(&info.id)?;
                if !terminal.known_session() {
                    conflicts.push(processes::Conflict {
                        pid: terminal.pid,
                        started: processes::start_time(terminal.pid).unwrap_or(0),
                        verified: false,
                    });
                }
            }
            if !conflicts.is_empty() {
                return Ok(OpenResult {
                    terminal: None,
                    conflicts,
                });
            }
        }
        if state.terminals.list().len() >= 32 {
            return Err("Close an existing terminal before opening more (32 maximum)".into());
        }
        let profile = if let Some(chat) = &chat {
            state.profiles.session(chat.agent, &chat.session_id)?
        } else {
            Some(state.profiles.selected(request.profile_id.as_deref().ok_or("Choose a profile")?)?)
        };
        let agent = chat.as_ref().map(|c| c.agent)
            .or_else(|| profile.as_ref().map(|p| p.agent))
            .ok_or("Choose an agent")?;
        if profile.as_ref().is_some_and(|p| p.agent != agent) {
            return Err("Saved profile agent does not match conversation".into());
        }
        let project = chat
            .as_ref()
            .map(|c| c.project.clone())
            .or(request.project)
            .ok_or("Choose a project folder")?;
        if !project.is_absolute() || !project.is_dir() {
            return Err("Project folder must be an existing absolute directory".into());
        }
        let project = project.canonicalize().map_err(|e| e.to_string())?;
        let new_id = uuid::Uuid::new_v4().to_string();
        let command = terminal::command(
            agent,
            &project,
            chat.as_ref()
                .map(|c| (c.session_id.as_str(), c.path.as_path())),
            &new_id,
            &request.resume_token,
            profile.as_ref().map_or(&[], |p| p.args.as_slice()),
        )?;
        if chat.is_none() && agent == Agent::Claude {
            if let Some(profile) = &profile {
                state.profiles.remember(&new_id, profile)?;
            }
        }
        let info = TerminalInfo {
            id: uuid::Uuid::new_v4().to_string(),
            agent,
            project,
            title: chat
                .as_ref()
                .map(|c| c.title.clone())
                .unwrap_or_else(|| format!("New {} chat", agent.command())),
            chat_key: chat.as_ref().map(|c| c.key.clone()),
            session_id: chat
                .as_ref()
                .map(|c| c.session_id.clone())
                .or_else(|| (agent == Agent::Claude).then_some(new_id)),
            resume_token: request.resume_token,
            profile,
            running: true,
        };
        let terminal = Terminal::spawn(info, command, request.rows, request.cols, output)?;
        let info = terminal.info();
        state.terminals.insert(terminal);
        Ok(OpenResult {
            terminal: Some(info),
            conflicts: Vec::new(),
        })
    })
    .await
}

#[tauri::command]
async fn take_over(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
    key: String,
    pid: u32,
    started: u64,
) -> Result<(), String> {
    local_window(&window)?;
    let state = state.inner().clone();
    blocking(move || {
        let _operation = state.operations.lock().map_err(|e| e.to_string())?;
        if state.terminals.closing.load(Ordering::Acquire) {
            return Err("App shutdown is in progress".into());
        }
        let chat = state.chat(&key)?;
        let tokens = processes::takeover(&chat, pid, started, &state.terminals.owned_pids())?;
        state
            .pending_takeovers
            .lock()
            .map_err(|e| e.to_string())?
            .insert(chat.key.clone(), tokens.clone());
        processes::wait_for_exit(&tokens, Duration::from_secs(5))?;
        state
            .pending_takeovers
            .lock()
            .map_err(|e| e.to_string())?
            .remove(&chat.key);
        Ok(())
    })
    .await
}

#[tauri::command]
async fn terminal_input(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
    id: String,
    data: Vec<u8>,
) -> Result<(), String> {
    local_window(&window)?;
    let terminal = state.terminals.get(&id)?;
    blocking(move || terminal.write(&data)).await
}

#[tauri::command]
fn terminal_ack(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
    id: String,
    sequence: u64,
) -> Result<(), String> {
    local_window(&window)?;
    state.terminals.get(&id)?.acknowledge(sequence);
    Ok(())
}

#[tauri::command]
fn terminal_resize(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
    id: String,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    local_window(&window)?;
    state.terminals.get(&id)?.resize(rows, cols)
}

#[tauri::command]
fn terminal_attach(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
    id: String,
    output: Channel<TerminalEvent>,
) -> Result<(), String> {
    local_window(&window)?;
    state.terminals.get(&id)?.attach(output);
    Ok(())
}

#[tauri::command]
async fn terminal_stop(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
    id: String,
) -> Result<(), String> {
    local_window(&window)?;
    let terminal = state.terminals.get(&id)?;
    blocking(move || terminal.stop()).await
}

#[tauri::command]
fn terminal_forget(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
    id: String,
) -> Result<(), String> {
    local_window(&window)?;
    state.terminals.forget(&id)
}

#[tauri::command]
async fn bind_pi_session(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
    id: String,
    session_id: Option<String>,
    project: Option<PathBuf>,
) -> Result<Option<Chat>, String> {
    local_window(&window)?;
    let state = state.inner().clone();
    blocking(move || {
        let terminal = state.terminals.get(&id)?;
        if terminal.info().agent != Agent::Pi {
            return Err("Not a Pi terminal".into());
        }
        let Some(session_id) = session_id else {
            terminal.bind(None, None, Some("New Pi chat".into()), project, true);
            return Ok(None);
        };
        // shortcut: Pi profile association needs native session metadata (1.7+); add legacy discovery if required.
        if let Some(profile) = &terminal.info().profile {
            state.profiles.remember(&session_id, profile)?;
        }
        let catalog = state
            .history
            .lock()
            .map_err(|e| e.to_string())?
            .scan(&state.roots);
        let chat = catalog
            .chats
            .into_iter()
            .find(|c| {
                c.agent == Agent::Pi
                    && c.session_id == session_id
                    && project.as_ref() == Some(&c.project)
            })
            .ok_or("Reported Pi session is not available in configured session locations")?;
        terminal.bind(
            Some(chat.key.clone()),
            Some(chat.session_id.clone()),
            Some(chat.title.clone()),
            Some(chat.project.clone()),
            true,
        );
        Ok(Some(chat))
    })
    .await
}

#[tauri::command]
async fn list_profiles(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
) -> Result<Vec<profiles::Profile>, String> {
    local_window(&window)?;
    let state = state.inner().clone();
    blocking(move || state.profiles.profiles()).await
}

#[tauri::command]
async fn save_profile(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
    profile: profiles::Profile,
) -> Result<Vec<profiles::Profile>, String> {
    local_window(&window)?;
    let state = state.inner().clone();
    blocking(move || state.profiles.upsert(profile)).await
}

#[tauri::command]
async fn delete_profile(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, State>,
    id: String,
) -> Result<Vec<profiles::Profile>, String> {
    local_window(&window)?;
    let state = state.inner().clone();
    blocking(move || state.profiles.delete(&id)).await
}

#[tauri::command]
async fn quit_app(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: tauri::State<'_, State>,
) -> Result<(), String> {
    local_window(&window)?;
    let state = state.inner().clone();
    blocking(move || {
        let _operation = state.operations.lock().map_err(|e| e.to_string())?;
        state.terminals.closing.store(true, Ordering::Release);
        let result = state.terminals.stop_all();
        if result.is_err() {
            state.terminals.closing.store(false, Ordering::Release);
        }
        result
    })
    .await?;
    app.exit(0);
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let mut root_warnings = Vec::new();
            let roots =
                history::session_roots(&mut root_warnings).map_err(std::io::Error::other)?;
            let profiles = profiles::Store::new(
                history::home()
                    .map_err(std::io::Error::other)?
                    .join(".pompom")
                    .join("profiles.json"),
            );
            profiles
                .migrate_from(app.path().app_data_dir()?.join("profiles.json"))
                .map_err(std::io::Error::other)?;
            app.manage(Arc::new(AppState {
                history: Mutex::new(History::default()),
                chats: Mutex::new(Vec::new()),
                roots,
                root_warnings,
                profiles,
                pending_takeovers: Mutex::new(HashMap::new()),
                terminals: Terminals::default(),
                operations: Mutex::new(()),
            }));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            overview,
            open_terminal,
            take_over,
            terminal_input,
            terminal_ack,
            terminal_resize,
            terminal_attach,
            terminal_stop,
            terminal_forget,
            bind_pi_session,
            list_profiles,
            save_profile,
            delete_profile,
            quit_app
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.state::<State>().busy() {
                    api.prevent_close();
                    let _ = window.emit("quit-requested", ());
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("Failed to build Pompom")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { api, .. } = event {
                if app.state::<State>().busy() {
                    api.prevent_exit();
                    let _ = app.emit("quit-requested", ());
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_flight_launch_prevents_close_even_before_process_is_registered() {
        let state = AppState {
            history: Mutex::new(History::default()),
            chats: Mutex::new(Vec::new()),
            roots: Vec::new(),
            root_warnings: Vec::new(),
            profiles: profiles::Store::new(PathBuf::from("unused-profiles.json")),
            pending_takeovers: Mutex::new(HashMap::new()),
            terminals: Terminals::default(),
            operations: Mutex::new(()),
        };
        assert!(!state.busy());
        {
            let _launch = state.operations.lock().unwrap();
            assert!(state.busy());
        }
        assert!(!state.busy());
    }
}
