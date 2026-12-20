//! IPC commands (parity with `ui/src/lib/ipc.ts` verified by `scripts/check-contracts.mjs`).

use std::sync::atomic::Ordering;

use glint_translate::{EngineConfig, TranslateRequest};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_clipboard_manager::ClipboardExt;

use crate::config::{self, Config};
use crate::pipeline::{self, CaptureMode};
use crate::session::SessionSnapshot;
use crate::{autostart, history, hotkeys, perf, popup, settings, tray, update, AppState};

type CmdResult<T> = Result<T, String>;

#[tauri::command]
pub fn get_config(state: State<'_, AppState>) -> Config {
    #[cfg(windows)]
    {
        let mut cfg = state.config();
        cfg.general.autostart = autostart::is_enabled();
        cfg
    }
    #[cfg(not(windows))]
    {
        state.config()
    }
}

#[tauri::command]
pub fn save_config(
    app: AppHandle,
    state: State<'_, AppState>,
    mut config: Config,
) -> CmdResult<()> {
    let previous = state.config();
    let current_autostart = {
        #[cfg(windows)]
        {
            autostart::is_enabled()
        }
        #[cfg(not(windows))]
        {
            previous.general.autostart
        }
    };

    // Apply OS autostart change before persisting config so a blocked/failed registry
    // write never leaves `config.json` and the UI claiming autostart is enabled.
    let mut autostart_err: Option<String> = None;
    if config.general.autostart != current_autostart {
        if let Err(e) = autostart::set_enabled(config.general.autostart) {
            log::warn!("autostart toggle failed: {e}");
            config.general.autostart = current_autostart;
            autostart_err = Some(e);
        }
    }

    config::save(&state.config_path, &config).map_err(|e| e.to_string())?;
    state.set_config(config.clone());

    if config.history.max_entries < previous.history.max_entries {
        state.history.set_limit(config.history.max_entries);
    }

    // A conflicting hotkey is reported to the caller, but must not skip the rest of the save.
    let hotkeys_result = if previous.hotkeys != config.hotkeys {
        let res = hotkeys::register(&app, &config.hotkeys).map_err(|e| e.to_string());
        tray::refresh(&app, res.as_ref().err().map(String::as_str));
        res
    } else {
        Ok(())
    };

    let _ = app.emit("config:changed", &config);
    if let Some(e) = autostart_err {
        return Err(e);
    }
    hotkeys_result
}

#[tauri::command]
pub fn get_session_snapshot(state: State<'_, AppState>) -> Option<SessionSnapshot> {
    state.session_snapshot()
}

#[tauri::command]
pub fn retranslate(app: AppHandle, text: String, source_lang: String, target_lang: String) -> u64 {
    pipeline::retranslate(&app, text, source_lang, target_lang)
}

#[tauri::command]
pub fn retranslate_engine(
    app: AppHandle,
    session_id: u64,
    engine_id: String,
    text: String,
    source_lang: String,
    target_lang: String,
) {
    pipeline::retranslate_engine(&app, session_id, engine_id, text, source_lang, target_lang);
}

#[tauri::command]
pub fn check_hotkey(app: AppHandle, accelerator: String) -> hotkeys::HotkeyStatus {
    hotkeys::check(&app, &accelerator)
}

#[tauri::command]
pub fn hotkeys_suspend(app: AppHandle, suspended: bool) -> CmdResult<()> {
    hotkeys::set_suspended(&app, suspended).map_err(|e| e.to_string())
}

/// Why an engine test failed; `code` lets the UI localize it (see `TranslateError::code`).
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineTestError {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after_secs: Option<u64>,
}

impl From<glint_translate::TranslateError> for EngineTestError {
    fn from(e: glint_translate::TranslateError) -> Self {
        Self {
            code: e.code(),
            message: e.user_message(),
            retry_after_secs: e.retry_after().map(|d| d.as_secs().max(1)),
        }
    }
}

/// Bypasses the cache and any rate-limit cool-down: the user asked for a real request.
#[tauri::command]
pub async fn test_engine(
    state: State<'_, AppState>,
    engine: EngineConfig,
) -> Result<String, EngineTestError> {
    let translator = glint_translate::build(&engine, &state.http)?;
    let target = state.config().translate.target_lang;
    let req = TranslateRequest {
        text: "Hello, world.".into(),
        source_lang: "en".into(),
        target_lang: if target.starts_with("en") {
            "zh-Hans".into()
        } else {
            target
        },
        secondary_lang: None,
    };
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    Ok(translator.translate(&req, tx).await?)
}

#[tauri::command]
pub fn copy_text(app: AppHandle, text: String) -> CmdResult<()> {
    app.clipboard().write_text(text).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn popup_set_pinned(state: State<'_, AppState>, pinned: bool) {
    state.popup_pinned.store(pinned, Ordering::Relaxed);
}

#[tauri::command]
pub fn popup_hide(app: AppHandle) {
    popup::hide(&app);
}

#[tauri::command]
pub fn popup_resize(app: AppHandle, height: f64) {
    popup::resize(&app, height);
}

#[tauri::command]
pub fn start_capture(app: AppHandle, window: tauri::Window, mode: String) {
    let mode = if mode == "ocr" {
        CaptureMode::Ocr
    } else {
        CaptureMode::Translate
    };
    // When Settings asked, get it out of the frozen frame (the popup hides itself in
    // `pipeline::start_capture`). The minimize animation needs a moment before BitBlt.
    if window.label() == settings::LABEL {
        let _ = window.minimize();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            pipeline::start_capture(&app, mode);
        });
        return;
    }
    pipeline::start_capture(&app, mode);
}

#[tauri::command]
pub fn start_input(app: AppHandle) {
    pipeline::start_input(&app);
}

#[tauri::command]
pub fn get_history(state: State<'_, AppState>) -> Vec<history::HistoryEntry> {
    state.history.list()
}

#[tauri::command]
pub fn delete_history_entry(state: State<'_, AppState>, id: u64) -> bool {
    state.history.delete(id)
}

#[tauri::command]
pub fn clear_history(state: State<'_, AppState>) {
    state.history.clear();
}

#[tauri::command]
pub fn load_history_entry(app: AppHandle, id: u64) -> bool {
    pipeline::restore_history_entry(&app, id)
}

#[tauri::command]
pub fn get_cached_update(state: State<'_, AppState>) -> Option<update::UpdateInfo> {
    state
        .latest_update
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

#[tauri::command]
pub async fn check_update(
    app: AppHandle,
    state: State<'_, AppState>,
    force: Option<bool>,
) -> CmdResult<update::UpdateInfo> {
    if !force.unwrap_or(true) {
        if let Some(cached) = state
            .latest_update
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            return Ok(cached);
        }
    }
    let current = app.package_info().version.to_string();
    let info = update::check_latest(&state.http, &current).await?;
    *state
        .latest_update
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(info.clone());
    Ok(info)
}

#[tauri::command]
pub fn get_perf_stats(app: AppHandle, state: State<'_, AppState>) -> perf::PerfStats {
    state.perf.stats(system_info(&app, &state))
}

#[tauri::command]
pub fn reset_perf_stats(state: State<'_, AppState>) {
    state.perf.reset();
}

#[tauri::command]
pub fn get_diagnostics(app: AppHandle, state: State<'_, AppState>) -> String {
    let stats = state.perf.stats(system_info(&app, &state));
    let cfg = state.config();
    let mut report = perf::diagnostics(&stats);
    // Settings that change the numbers; never keys or endpoints.
    let engines: Vec<String> = cfg
        .translate
        .engines
        .iter()
        .filter(|e| e.enabled)
        .map(|e| format!("{}({})", e.id, e.kind))
        .collect();
    report.push_str(&format!(
        "\nOCR 引擎: {}  合并段落: {}\n已启用翻译: {}\n",
        cfg.ocr.engine,
        cfg.ocr.merge_lines,
        engines.join(", ")
    ));
    report
}

fn system_info(app: &AppHandle, state: &AppState) -> perf::SystemInfo {
    #[cfg(windows)]
    let os = format!("Windows build {}", popup::windows_build());
    #[cfg(not(windows))]
    let os = std::env::consts::OS.to_string();
    perf::SystemInfo {
        app: app.package_info().version.to_string(),
        os,
        cpu_threads: std::thread::available_parallelism().map_or(0, |n| n.get() as u32),
        webview: tauri::webview_version().unwrap_or_else(|_| "-".into()),
        monitors: state.perf.monitors(),
    }
}

#[tauri::command]
pub fn open_settings(app: AppHandle) {
    settings::open(&app);
}
