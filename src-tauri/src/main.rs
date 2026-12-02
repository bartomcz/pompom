#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod chats;
mod runner;
mod sessions;
mod tasks;

use std::sync::Arc;
use tauri::Manager;

type TaskService = Result<Arc<tasks::Scheduler>, String>;
type ChatService = Result<Arc<chats::Chats>, String>;

#[tauri::command]
async fn list_chats(service: tauri::State<'_, ChatService>) -> Result<chats::Snapshot, String> {
    service.inner().as_ref().map_err(Clone::clone)?.snapshot()
}

#[tauri::command]
async fn get_chat(
    service: tauri::State<'_, ChatService>,
    id: String,
) -> Result<chats::Detail, String> {
    service.inner().as_ref().map_err(Clone::clone)?.detail(&id)
}

#[tauri::command]
async fn create_chat(
    service: tauri::State<'_, ChatService>,
    input: chats::NewChat,
) -> Result<String, String> {
    let chats = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || chats.create(input))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn import_chat(
    service: tauri::State<'_, ChatService>,
    session_key: String,
) -> Result<String, String> {
    let chats = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || chats.import_session(&session_key))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn control_chat(
    service: tauri::State<'_, ChatService>,
    id: String,
    trusted: bool,
) -> Result<(), String> {
    let chats = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || chats.take_control(&id, trusted))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn send_chat(
    service: tauri::State<'_, ChatService>,
    id: String,
    prompt: String,
) -> Result<(), String> {
    let chats = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || chats.send(&id, prompt))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn stop_chat(service: tauri::State<'_, ChatService>, id: String) -> Result<(), String> {
    service.inner().as_ref().map_err(Clone::clone)?.stop(&id)
}

#[tauri::command]
async fn terminal_chat(
    service: tauri::State<'_, ChatService>,
    id: String,
) -> Result<String, String> {
    let chats = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || chats.release_terminal(&id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn delete_chat(service: tauri::State<'_, ChatService>, id: String) -> Result<(), String> {
    let chats = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || chats.remove(&id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn list_tasks(service: tauri::State<'_, TaskService>) -> Result<tasks::Snapshot, String> {
    let scheduler = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || scheduler.snapshot())
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn save_task(
    service: tauri::State<'_, TaskService>,
    input: tasks::TaskInput,
) -> Result<(), String> {
    let scheduler = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || scheduler.save(input))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn delete_task(service: tauri::State<'_, TaskService>, id: String) -> Result<(), String> {
    let scheduler = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || scheduler.remove(&id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn set_task_enabled(
    service: tauri::State<'_, TaskService>,
    id: String,
    enabled: bool,
) -> Result<(), String> {
    let scheduler = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || scheduler.set_enabled(&id, enabled))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn run_task(service: tauri::State<'_, TaskService>, id: String) -> Result<(), String> {
    let scheduler = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || scheduler.run_now(&id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn stop_task(service: tauri::State<'_, TaskService>, id: String) -> Result<(), String> {
    let scheduler = service.inner().clone()?;
    tauri::async_runtime::spawn_blocking(move || scheduler.stop_run(&id))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn list_sessions() -> Result<sessions::Snapshot, String> {
    tauri::async_runtime::spawn_blocking(sessions::scan)
        .await
        .map_err(|error| error.to_string())?
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let service: TaskService = std::env::var_os("HOME")
                .ok_or_else(|| "HOME is not set".to_string())
                .and_then(|home| tasks::Scheduler::open(std::path::Path::new(&home)));
            if let Ok(scheduler) = &service {
                scheduler.start();
            }
            app.manage(service);
            let chat_service: ChatService = std::env::var_os("HOME")
                .ok_or_else(|| "HOME is not set".to_string())
                .and_then(|home| chats::Chats::open(std::path::Path::new(&home)));
            if let Ok(chats) = &chat_service {
                chats.start();
            }
            app.manage(chat_service);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_sessions,
            list_tasks,
            save_task,
            delete_task,
            set_task_enabled,
            run_task,
            stop_task,
            list_chats,
            get_chat,
            create_chat,
            import_chat,
            control_chat,
            send_chat,
            stop_chat,
            terminal_chat,
            delete_chat
        ])
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                window.app_handle().exit(0);
            }
        })
        .build(tauri::generate_context!())
        .expect("Failed to build Pompom")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                let tasks = app.state::<TaskService>().inner().clone();
                let chats = app.state::<ChatService>().inner().clone();
                std::thread::scope(|scope| {
                    scope.spawn(|| {
                        if let Ok(tasks) = tasks {
                            tasks.shutdown();
                        }
                    });
                    scope.spawn(|| {
                        if let Ok(chats) = chats {
                            chats.shutdown();
                        }
                    });
                });
            }
        });
}
