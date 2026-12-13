pub mod agent;
pub mod hook_server;
pub mod pty;
pub mod state;

use state::{AgentSink, AppState};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

/// Sends agent output and exits to the window as `agent-output` / `agent-exit` events.
struct TauriSink(AppHandle);

impl AgentSink for TauriSink {
    fn output(&self, chunk: String) {
        let _ = self.0.emit("agent-output", chunk);
    }
    fn exit(&self, code: Option<i32>) {
        let _ = self.0.emit("agent-exit", code);
    }
}

type AppStateRef<'a> = State<'a, Arc<AppState>>;

#[tauri::command]
async fn agent_start(app: AppHandle, state: AppStateRef<'_>, cols: u16, rows: u16, fresh: bool) -> Result<(), String> {
    let st = state.inner().clone();
    let sink: Arc<dyn AgentSink> = Arc::new(TauriSink(app));
    tauri::async_runtime::spawn_blocking(move || st.start_agent(sink, cols, rows, fresh))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn agent_write(state: AppStateRef<'_>, data: String) -> Result<(), String> {
    state.write_agent(data.as_bytes())
}

#[tauri::command]
async fn agent_resize(state: AppStateRef<'_>, cols: u16, rows: u16) -> Result<(), String> {
    state.resize_agent(cols, rows)
}

#[tauri::command]
async fn agent_stop(state: AppStateRef<'_>) -> Result<(), String> {
    state.stop_agent();
    Ok(())
}

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let config = app.path().app_config_dir()?;
            let temp = std::env::temp_dir().join(format!("mpluscode-{}", std::process::id()));
            app.manage(AppState::new(config.join("settings.json"), temp));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![agent_start, agent_write, agent_resize, agent_stop])
        .build(tauri::generate_context!())
        .expect("error while building M+Code")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                if let Some(st) = app.try_state::<Arc<AppState>>() {
                    st.shutdown();
                }
            }
        });
}
