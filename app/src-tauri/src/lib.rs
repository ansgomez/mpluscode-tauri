pub mod agent;
pub mod builds;
pub mod commands;
pub mod hook_server;
pub mod nav;
pub mod pty;
pub mod serve;
pub mod session;
pub mod state;
pub mod watch;

use commands::TauriEvents;
use session::{Session, SessionConfig};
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

/// The dev server's URL (debug builds only: `tauri dev`).
fn dev_url<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<tauri::Url> {
    if cfg!(debug_assertions) {
        app.config().build.dev_url.clone()
    } else {
        None
    }
}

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
    let commands: Box<dyn Fn(tauri::ipc::Invoke) -> bool + Send + Sync> = Box::new(tauri::generate_handler![
        agent_start,
        agent_write,
        agent_resize,
        agent_stop,
        commands::open_folder,
        commands::recent_folders,
        commands::get_settings,
        commands::set_settings,
        commands::select,
        commands::deck_slides,
        commands::rebuild,
        commands::build_log,
        commands::copy_context,
    ]);
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(nav::guard())
        // The viewer's files: only the open course's (see `serve`).
        .register_asynchronous_uri_scheme_protocol(serve::SCHEME, |ctx, request, responder| {
            let app = ctx.app_handle();
            let session = app.try_state::<Arc<Session>>().map(|s| s.inner().clone());
            let origins = nav::app_origins(dev_url(app).as_ref());
            let header = |h: tauri::http::HeaderName| request.headers().get(h).and_then(|v| v.to_str().ok()).map(str::to_string);
            let (range, origin) = (header(tauri::http::header::RANGE), header(tauri::http::header::ORIGIN));
            let path = request.uri().path().to_string();
            std::thread::spawn(move || {
                let response = match session {
                    Some(s) => {
                        let req = serve::Req { path: &path, range: range.as_deref(), origin: origin.as_deref() };
                        serve::respond(s.served(), &req, &origins)
                    }
                    None => tauri::http::Response::builder()
                        .status(tauri::http::StatusCode::SERVICE_UNAVAILABLE)
                        .body(Vec::new())
                        .unwrap_or_default(),
                };
                responder.respond(response);
            });
        })
        .setup(|app| {
            let config = app.path().app_config_dir()?;
            let state = AppState::new(config.join("settings.json"), &std::env::temp_dir())?;
            let session = Session::new(state.clone(), Arc::new(TauriEvents(app.handle().clone())), SessionConfig::real());
            session.install();
            app.manage(state);
            app.manage(session);
            Ok(())
        })
        // App commands only for the app page. Tauri counts every registered scheme (`mpc`) as
        // a local origin, and WebView2 injects the IPC script into the deck iframe too. The
        // iframe's origin is opaque (its requests carry `Origin: null`, which Tauri's IPC
        // protocol already refuses); this check stays in case that ever changes.
        .invoke_handler(move |invoke| {
            let origin = invoke.message.headers().get(tauri::http::header::ORIGIN).and_then(|v| v.to_str().ok());
            let app = invoke.message.webview().app_handle().clone();
            if !nav::is_app_ipc_origin(origin, &nav::app_origins(dev_url(&app).as_ref())) {
                eprintln!("M+Code: refused command {} from origin {origin:?}", invoke.message.command());
                invoke.resolver.reject("This command is only available to the M+Code window.");
                return true;
            }
            commands(invoke)
        })
        .build(tauri::generate_context!())
        .expect("error while building M+Code")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                if let Some(s) = app.try_state::<Arc<Session>>() {
                    s.shutdown();
                }
                if let Some(st) = app.try_state::<Arc<AppState>>() {
                    st.shutdown();
                }
            }
        });
}
