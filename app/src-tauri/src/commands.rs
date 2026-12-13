//! Tauri commands of the course session (thin: the logic is in `session`).

use crate::session::{AppEvent, CourseView, EventSink, Session, SlideView};
use mpluscode_core::CourseSettings;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

/// Sends session events to the window.
pub struct TauriEvents(pub AppHandle);

impl EventSink for TauriEvents {
    fn emit(&self, event: AppEvent) {
        let _ = self.0.emit(event.name(), event.payload());
    }
}

type SessionRef<'a> = State<'a, Arc<Session>>;

/// Runs `f` off the async runtime (scans, file reads, settings writes).
async fn blocking<T: Send + 'static>(s: &SessionRef<'_>, f: impl FnOnce(&Session) -> T + Send + 'static) -> Result<T, String> {
    let s = s.inner().clone();
    tauri::async_runtime::spawn_blocking(move || f(&s)).await.map_err(|e| e.to_string())
}

/// Lets the viewer load the course's files (PDF, HTML and what the HTML links to) through
/// the asset protocol.
fn allow_root(app: &AppHandle, view: &CourseView) {
    if let Err(e) = app.asset_protocol_scope().allow_directory(&view.root, true) {
        eprintln!("M+Code: cannot allow the viewer to read the course: {e}");
    }
}

#[tauri::command]
pub async fn open_folder(app: AppHandle, session: SessionRef<'_>, path: String) -> Result<CourseView, String> {
    let view = blocking(&session, move |s| s.open_folder(&PathBuf::from(path))).await??;
    allow_root(&app, &view);
    Ok(view)
}

#[tauri::command]
pub async fn recent_folders(session: SessionRef<'_>) -> Result<Vec<String>, String> {
    blocking(&session, |s| s.recent_folders()).await
}

#[tauri::command]
pub async fn get_settings(session: SessionRef<'_>) -> Result<CourseSettings, String> {
    Ok(session.get_settings())
}

#[tauri::command]
pub async fn set_settings(app: AppHandle, session: SessionRef<'_>, settings: CourseSettings) -> Result<(), String> {
    if let Some(view) = blocking(&session, move |s| s.set_settings(settings)).await?? {
        allow_root(&app, &view);
    }
    Ok(())
}

#[tauri::command]
pub async fn select(session: SessionRef<'_>, deck_index: Option<usize>, slide: Option<usize>) -> Result<(), String> {
    blocking(&session, move |s| s.select(deck_index, slide)).await?
}

#[tauri::command]
pub async fn deck_slides(session: SessionRef<'_>, deck_index: usize) -> Result<Vec<SlideView>, String> {
    blocking(&session, move |s| s.deck_slides(deck_index)).await?
}

#[tauri::command]
pub async fn rebuild(session: SessionRef<'_>, deck_index: usize) -> Result<(), String> {
    blocking(&session, move |s| s.rebuild(deck_index)).await?
}

#[tauri::command]
pub async fn build_log(session: SessionRef<'_>) -> Result<String, String> {
    Ok(session.build_log())
}

#[tauri::command]
pub async fn copy_context(session: SessionRef<'_>) -> Result<String, String> {
    blocking(&session, |s| s.context()).await
}
