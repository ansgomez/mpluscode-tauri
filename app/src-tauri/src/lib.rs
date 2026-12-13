pub mod agent;
pub mod builds;
pub mod commands;
pub mod deck;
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

/// The main page's epoch: it sends it with its deck reports, so late reports from a page that
/// was reloaded are dropped.
#[tauri::command]
async fn deck_epoch(deck: State<'_, Arc<deck::Deck>>) -> Result<u64, String> {
    Ok(deck.epoch())
}

/// Shows the deck page `url` (an `mpc` HTML URL; null: none) at `slide` in the deck webview.
#[tauri::command]
async fn deck_load(app: AppHandle, deck: State<'_, Arc<deck::Deck>>, epoch: u64, url: Option<String>, slide: u32) -> Result<(), String> {
    let d = deck.inner().clone();
    // Off the async runtime: creating the webview waits for the main thread.
    tauri::async_runtime::spawn_blocking(move || d.load(epoch, url.as_deref(), slide, |u, b| deck::create(&app, u, b)))
        .await
        .map_err(|e| e.to_string())?
}

/// Moves the deck to `slide` (an integer: the script is built from it).
#[tauri::command]
async fn deck_goto(deck: State<'_, Arc<deck::Deck>>, slide: u32) -> Result<(), String> {
    deck.goto(slide);
    Ok(())
}

/// Places the deck webview over the viewer area (`rect` in CSS pixels); null hides it.
#[tauri::command]
async fn deck_bounds(deck: State<'_, Arc<deck::Deck>>, epoch: u64, rect: Option<deck::ViewerRect>) -> Result<(), String> {
    deck.set_bounds(epoch, rect);
    Ok(())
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
        deck_epoch,
        deck_load,
        deck_goto,
        deck_bounds,
    ]);
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(nav::guard())
        // The viewer's files: only the open course's (see `serve`). Plus the deck webview's slide
        // beacon (`serve::SLIDE_BEACON`), which it uses instead of IPC.
        .register_asynchronous_uri_scheme_protocol(serve::SCHEME, |ctx, request, responder| {
            let app = ctx.app_handle();
            let session = app.try_state::<Arc<Session>>().map(|s| s.inner().clone());
            let origins = nav::app_origins(dev_url(app).as_ref());
            let header = |h: tauri::http::HeaderName| request.headers().get(h).and_then(|v| v.to_str().ok()).map(str::to_string);
            let (range, origin) = (header(tauri::http::header::RANGE), header(tauri::http::header::ORIGIN));
            let service_worker = request.headers().contains_key("service-worker");
            let path = request.uri().path().to_string();
            let query = request.uri().query().map(str::to_string);
            let from_deck = ctx.webview_label() == nav::DECK;
            std::thread::spawn(move || {
                let status = |code| {
                    tauri::http::Response::builder()
                        .status(code)
                        .header(tauri::http::header::CONTENT_SECURITY_POLICY, serve::ASSET_CSP)
                        .body(Vec::new())
                        .unwrap_or_default()
                };
                let response = match session {
                    // Only the deck webview reports slides.
                    Some(_) if path == serve::SLIDE_BEACON && !from_deck => status(tauri::http::StatusCode::FORBIDDEN),
                    Some(s) if path == serve::SLIDE_BEACON => serve::slide_beacon(query.as_deref(), |p, n| s.deck_slide(p, n)),
                    Some(s) => {
                        let req = serve::Req { path: &path, range: range.as_deref(), origin: origin.as_deref(), service_worker };
                        serve::respond(s.served(), &req, &origins)
                    }
                    None => status(tauri::http::StatusCode::SERVICE_UNAVAILABLE),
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
            app.manage(Arc::new(deck::Deck::<tauri::Webview>::default()));
            Ok(())
        })
        // App commands only for the main webview. The label is the one Tauri gave the webview the
        // request arrived from, not anything the page sends (headers such as `Origin` can be
        // forged on the postMessage IPC path). The deck webview gets Tauri's IPC script like any
        // webview, so this is what refuses it; plugin commands are refused by the capability,
        // which names the `main` webview only.
        .invoke_handler(move |invoke| {
            let label = invoke.message.webview().label().to_string();
            if !nav::is_allowed_invoke(&label) {
                eprintln!("M+Code: refused command {} from the {label:?} webview", invoke.message.command());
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
