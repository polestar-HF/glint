//! Capture → select → OCR → translate.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use glint_overlay::{
    Action, CaptureOverlayStats, Outcome, OverlayOptions, PhysRect, Selection, ToastOptions,
    ToastTheme, ToastTone,
};
use glint_translate::{EngineEvent, TranslateRequest};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_clipboard_manager::ClipboardExt;

use crate::config::Config;
use crate::perf::{EngineSample, MonitorInfo, Sample};
use crate::popup::{self, Anchor};
use crate::session::*;
use crate::AppState;

/// Release parked hidden overlay windows and GPU surfaces after 5 minutes of inactivity so
/// idle tray memory stays under budget.
const OVERLAY_IDLE_RELEASE: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    Translate,
    Ocr,
    Silent,
}

pub struct OverlayJob {
    opts: OverlayOptions,
    popup_was_visible: bool,
    /// When the hotkey (or tray / command) asked for the capture.
    requested_at: Instant,
}

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

fn is_en(cfg: &Config) -> bool {
    cfg.general.ui_language.starts_with("en")
}

fn toast_theme(cfg: &Config) -> ToastTheme {
    match cfg.ui.theme.as_str() {
        "light" => ToastTheme::Light,
        "dark" => ToastTheme::Dark,
        _ => ToastTheme::System,
    }
}

/// Shows a lightweight native Win32/Direct2D toast without touching WebView2.
pub fn show_toast(
    app: &AppHandle,
    text: String,
    tone: ToastTone,
    duration_ms: u32,
    work_area: Option<PhysRect>,
    scale: Option<f32>,
) {
    let cfg = app.state::<AppState>().config();
    glint_overlay::show_toast(ToastOptions {
        text,
        tone,
        theme: toast_theme(&cfg),
        duration_ms,
        work_area,
        scale,
    });
}

pub(crate) fn format_silent_ocr_success(text: &str, en: bool) -> String {
    let (count, preview) = glint_overlay::format_copy_preview(text, 28);
    if preview.is_empty() {
        if en {
            format!("Copied {count} chars")
        } else {
            format!("已复制 {count} 字")
        }
    } else if en {
        format!("Copied {count} chars · {preview}")
    } else {
        format!("已复制 {count} 字 · {preview}")
    }
}

fn fallback_work_area() -> PhysRect {
    PhysRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1040,
    }
}

fn fallback_anchor() -> Anchor {
    let wa = fallback_work_area();
    popup::anchor_centered(wa, 1.0)
}

/// The overlay pumps its own Win32 message loop, so it runs on one long-lived thread of its
/// own (never the Tauri main thread or a tokio worker); jobs arrive over a channel.
pub fn spawn_overlay_worker(app: AppHandle) -> std::io::Result<Sender<OverlayJob>> {
    let (tx, rx) = std::sync::mpsc::channel::<OverlayJob>();
    std::thread::Builder::new()
        .name("glint-overlay".into())
        .spawn(move || {
            let mut has_warm_surfaces = false;
            loop {
                let job = if has_warm_surfaces {
                    match rx.recv_timeout(OVERLAY_IDLE_RELEASE) {
                        Ok(job) => job,
                        Err(RecvTimeoutError::Timeout) => {
                            glint_overlay::release_cached_resources();
                            has_warm_surfaces = false;
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(job) => job,
                        Err(_) => break,
                    }
                };

                if job.popup_was_visible {
                    // Wait one DWM composition frame (~6–16 ms) so the popup is gone before BitBlt.
                    glint_overlay::wait_for_dwm_frame();
                }
                let capture_started = Instant::now();
                let mut stats = CaptureOverlayStats::default();
                let outcome = glint_overlay::capture_and_select(&job.opts, &mut stats);
                has_warm_surfaces = outcome.is_ok();

                let state = app.state::<AppState>();
                if !stats.monitors.is_empty() {
                    let monitors = stats
                        .monitors
                        .iter()
                        .map(|&(width, height, scale)| MonitorInfo {
                            width,
                            height,
                            scale,
                        })
                        .collect();
                    state.perf.set_monitors(monitors);
                }
                state.capturing.store(false, Ordering::SeqCst);

                let captured_at = stats.captured_at.unwrap_or_else(Instant::now);
                let timings = CaptureTimings {
                    hotkey_to_overlay_ms: stats
                        .shown_at
                        .map(|t| ms(t.saturating_duration_since(job.requested_at))),
                    capture_ms: ms(captured_at.saturating_duration_since(capture_started)),
                    overlay_ms: stats
                        .shown_at
                        .map(|t| ms(t.saturating_duration_since(captured_at))),
                };
                match outcome {
                    Ok(Outcome::Selected(sel)) => run_session(&app, sel, timings, job.requested_at),
                    Ok(Outcome::Cancelled) => state.perf.record(capture_sample(&timings)),
                    Err(e) => log::error!("capture failed: {e}"),
                }
            }
        })?;
    Ok(tx)
}

/// Entry point for hotkeys, tray and the `start_capture` command.
pub fn start_capture(app: &AppHandle, mode: CaptureMode) {
    let state = app.state::<AppState>();
    if state.capturing.swap(true, Ordering::SeqCst) {
        return; // overlay already up: ignore the repeated hotkey
    }
    let cfg = state.config();
    state.ocr.preload(cfg.ocr.engine.clone());

    // Keep our own popup out of the frozen frame.
    let popup_was_visible = popup::is_visible(app);
    if popup_was_visible {
        popup::hide(app);
    }

    let opts = OverlayOptions {
        default_action: match mode {
            CaptureMode::Translate => Action::Translate,
            CaptureMode::Ocr => Action::OcrOnly,
            CaptureMode::Silent => Action::CopyText,
        },
        accent: cfg.ui.accent_rgb(),
        snap_windows: cfg.overlay.snap_windows,
        show_magnifier: cfg.overlay.magnifier,
    };
    if state
        .overlay_tx
        .send(OverlayJob {
            opts,
            popup_was_visible,
            requested_at: Instant::now(),
        })
        .is_err()
    {
        log::error!("overlay worker is gone");
        state.capturing.store(false, Ordering::SeqCst);
    }
}

/// Captures the currently selected text from the foreground app (UIA first, simulated copy
/// fallback) and translates it in the popup. Shows a lightweight native toast if nothing is
/// selected, avoiding any WebView2 creation.
pub fn start_selection(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.capturing.load(Ordering::SeqCst) {
        return;
    }
    if state.selecting.swap(true, Ordering::SeqCst) {
        return;
    }

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let captured = tokio::task::spawn_blocking(crate::selection::capture_selected_text)
            .await
            .unwrap_or_else(|_| crate::selection::SelectionCapture::empty());
        let state = app.state::<AppState>();
        state.selecting.store(false, Ordering::SeqCst);

        let cfg = state.config();
        let Some(text) = captured.text else {
            let msg = if is_en(&cfg) {
                "No text selected"
            } else {
                "未检测到选中文本"
            };
            show_toast(&app, msg.into(), ToastTone::Info, 1800, None, None);
            return;
        };

        let anchor = captured
            .rect
            .and_then(|r| glint_overlay::anchor_for_rect(r).ok())
            .or_else(|| glint_overlay::cursor_anchor().ok())
            .map(|m| Anchor {
                rect: m.rect,
                work_area: m.work_area,
                scale: m.scale as f64,
            })
            .unwrap_or_else(fallback_anchor);

        // Pure-text language detection: ~0.05 ms, never loads ONNX models.
        let detected = glint_ocr::postprocess::detect_lang(&text);
        let target = effective_target(
            &cfg.translate.source_lang,
            detected.as_deref(),
            &cfg.translate.target_lang,
            &cfg.translate.secondary_lang,
        );

        let session_id = state.next_session_id();
        log::info!(
            "session {session_id}: selection via {:?} ({} chars)",
            captured.method,
            text.chars().count()
        );
        begin_text_session(
            &app,
            session_id,
            SourceOrigin::Selection,
            &cfg.translate.source_lang,
            &target,
            text.clone(),
            detected,
        );
        popup::show_at(&app, anchor);

        let app2 = app.clone();
        let source = cfg.translate.source_lang.clone();
        let detected_for_history = detected.clone();
        let task = tauri::async_runtime::spawn(async move {
            let engines = translate(
                &app2,
                session_id,
                text.clone(),
                source.clone(),
                target.clone(),
            )
            .await;
            record_translate_history(
                &app2,
                session_id,
                SourceOrigin::Selection,
                source,
                target,
                detected_for_history,
                text,
            );
            app2.state::<AppState>().perf.record(Sample {
                engines,
                ..Default::default()
            });
        });
        state.replace_session_task(task);
    });
}

/// Opens the popup in quick-input mode (upper-center of the active monitor, textarea focused).
/// Re-triggering while already visible toggles closed if empty & focused, or re-focuses an
/// unfocused draft.
pub fn start_input(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.capturing.load(Ordering::SeqCst) {
        return;
    }
    if popup::is_visible(app) {
        if let Some(snap) = state.session_snapshot() {
            if snap.origin == SourceOrigin::Input {
                let empty = snap.text.as_deref().unwrap_or("").trim().is_empty();
                if empty && popup::is_focused(app) {
                    popup::hide(app);
                } else {
                    popup::focus(app);
                }
                return;
            }
        }
    }

    let cfg = state.config();
    let session_id = state.next_session_id();
    state.abort_session_task();
    begin_text_session(
        app,
        session_id,
        SourceOrigin::Input,
        &cfg.translate.source_lang,
        &cfg.translate.target_lang,
        String::new(),
        None,
    );

    let (work_area, scale) = glint_overlay::cursor_anchor()
        .map(|m| (m.work_area, m.scale as f64))
        .unwrap_or_else(|_| (fallback_work_area(), 1.0));
    popup::show_at(app, popup::anchor_centered(work_area, scale));
}

/// Restores a saved history item into the current popup session without making network calls.
pub fn restore_history_entry(app: &AppHandle, id: u64) -> bool {
    let state = app.state::<AppState>();
    let Some(entry) = state.history.get(id) else {
        return false;
    };
    state.abort_session_task();
    let session_id = state.next_session_id();
    let mut snapshot = SessionSnapshot::new(
        session_id,
        entry.mode,
        entry.origin,
        entry.source_lang,
        entry.target_lang,
    );
    snapshot.ocr.status = Status::Done;
    snapshot.text = Some(entry.text);
    snapshot.detected_lang = entry.detected_lang;
    snapshot.translations = entry
        .translations
        .into_iter()
        .map(|t| TranslationState {
            engine_id: t.engine_id,
            engine_name: t.engine_name,
            status: Status::Done,
            text: t.text,
            delta_count: 0,
            message: None,
            code: None,
            retry_after_secs: None,
            elapsed_ms: None,
            first_token_ms: None,
            started: None,
        })
        .collect();
    state.set_session(snapshot.clone());
    let _ = app.emit("session:restore", snapshot);
    true
}

fn record_ocr_history(
    app: &AppHandle,
    source_lang: String,
    target_lang: String,
    detected_lang: Option<String>,
    text: String,
) {
    let state = app.state::<AppState>();
    let cfg = state.config();
    if !cfg.history.enabled {
        return;
    }
    state.history.record(
        cfg.history.max_entries,
        crate::history::NewHistoryEntry {
            mode: Mode::Ocr,
            origin: SourceOrigin::Ocr,
            source_lang,
            target_lang,
            detected_lang,
            text,
            translations: Vec::new(),
        },
    );
}

fn record_translate_history(
    app: &AppHandle,
    session_id: u64,
    origin: SourceOrigin,
    source_lang: String,
    target_lang: String,
    detected_lang: Option<String>,
    text: String,
) {
    let state = app.state::<AppState>();
    let cfg = state.config();
    if !cfg.history.enabled {
        return;
    }
    let translations = state
        .update_session(session_id, |s| {
            s.translations
                .iter()
                .filter(|t| t.status == Status::Done && !t.text.trim().is_empty())
                .map(|t| crate::history::HistoryTranslation {
                    engine_id: t.engine_id.clone(),
                    engine_name: t.engine_name.clone(),
                    text: t.text.clone(),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    state.history.record(
        cfg.history.max_entries,
        crate::history::NewHistoryEntry {
            mode: Mode::Translate,
            origin,
            source_lang,
            target_lang,
            detected_lang,
            text,
            translations,
        },
    );
}

fn capture_sample(t: &CaptureTimings) -> Sample {
    Sample {
        hotkey_to_overlay: t.hotkey_to_overlay_ms.map(|v| v as f64),
        capture: Some(t.capture_ms as f64),
        overlay: t.overlay_ms.map(|v| v as f64),
        ..Default::default()
    }
}

fn run_session(app: &AppHandle, sel: Selection, timings: CaptureTimings, requested_at: Instant) {
    let state = app.state::<AppState>();
    let cfg = state.config();
    let session_id = state.next_session_id();
    let silent = sel.action == Action::CopyText;
    let mode = if sel.action == Action::OcrOnly {
        Mode::Ocr
    } else {
        Mode::Translate
    };

    if !silent {
        begin_session(
            app,
            session_id,
            mode,
            SourceOrigin::Ocr,
            &cfg.translate.source_lang,
            &cfg.translate.target_lang,
            Some(timings),
        );
        popup::show_at(
            app,
            Anchor {
                rect: sel.rect,
                work_area: sel.work_area,
                scale: sel.scale as f64,
            },
        );
    }

    let app = app.clone();
    let task = tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let ocr = state.ocr.clone();
        let engine_kind = cfg.ocr.engine.clone();
        let opts = glint_ocr::OcrOptions {
            merge_lines: cfg.ocr.merge_lines,
            lang_hint: cfg.translate.source_lang.clone(),
        };
        let started = Instant::now();
        let ocr2 = ocr.clone();
        let result = tokio::task::spawn_blocking(move || {
            let engine = ocr2.get(&engine_kind)?;
            engine
                .recognize_with_timings(&sel.image, &opts)
                .map_err(anyhow::Error::from)
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r);
        let elapsed_ms = ms(started.elapsed());

        let mut sample = capture_sample(&timings);
        let (result, stage) = match result {
            Ok(r) => r,
            Err(e) => {
                state.perf.record(sample);
                log::error!("ocr failed: {e:#}");
                let message = ocr_user_message(&e);
                if silent {
                    let toast_msg = if is_en(&cfg) {
                        "Text recognition failed".to_string()
                    } else {
                        message
                    };
                    show_toast(
                        &app,
                        toast_msg,
                        ToastTone::Error,
                        2400,
                        Some(sel.work_area),
                        Some(sel.scale),
                    );
                } else {
                    state.update_session(session_id, |s| {
                        s.ocr.status = Status::Error;
                        s.ocr.message = Some(message.clone());
                    });
                    let _ = app.emit(
                        "ocr:error",
                        SessionError {
                            session_id,
                            message,
                        },
                    );
                }
                return;
            }
        };

        let load = ocr.loaded_since(requested_at);
        let ocr_timings = OcrTimings {
            load_ms: load.map(ms),
            det_ms: stage.map(|t| ms(t.detect)),
            rec_ms: stage.map(|t| ms(t.recognize)),
        };
        // Recognition proper; waiting for a (pre)load is accounted for separately.
        sample.ocr = Some(stage.map_or(elapsed_ms, |t| ms(t.total)) as f64);
        sample.ocr_wall = Some(elapsed_ms as f64);
        sample.ocr_cold = load.is_some();
        sample.ocr_load = load.map(|d| ms(d) as f64);
        sample.det = ocr_timings.det_ms.map(|v| v as f64);
        sample.rec = ocr_timings.rec_ms.map(|v| v as f64);
        log::info!(
            "session {session_id}: capture {} ms, overlay {:?} ms, ocr {elapsed_ms} ms ({ocr_timings:?})",
            timings.capture_ms,
            timings.overlay_ms
        );

        if silent {
            let en = is_en(&cfg);
            if result.text.trim().is_empty() {
                let msg = if en {
                    "No text found"
                } else {
                    "未识别到文字"
                };
                show_toast(
                    &app,
                    msg.into(),
                    ToastTone::Warning,
                    1800,
                    Some(sel.work_area),
                    Some(sel.scale),
                );
            } else {
                record_ocr_history(
                    &app,
                    cfg.translate.source_lang.clone(),
                    cfg.translate.target_lang.clone(),
                    result.detected_lang.clone(),
                    result.text.clone(),
                );
                match app.clipboard().write_text(result.text.clone()) {
                    Ok(()) => {
                        show_toast(
                            &app,
                            format_silent_ocr_success(&result.text, en),
                            ToastTone::Success,
                            1800,
                            Some(sel.work_area),
                            Some(sel.scale),
                        );
                    }
                    Err(e) => {
                        log::error!("clipboard write failed: {e}");
                        let msg = if en {
                            "Could not copy to clipboard"
                        } else {
                            "写入剪贴板失败"
                        };
                        show_toast(
                            &app,
                            msg.into(),
                            ToastTone::Error,
                            2400,
                            Some(sel.work_area),
                            Some(sel.scale),
                        );
                    }
                }
            }
            state.perf.record(sample);
            return;
        }

        let payload = OcrPayload {
            session_id,
            result: result.clone(),
            elapsed_ms,
            timings: ocr_timings,
        };
        state.update_session(session_id, |s| {
            s.ocr.status = Status::Done;
            s.ocr.result = Some(payload.clone());
        });
        let _ = app.emit("ocr:result", payload);

        if mode == Mode::Ocr && !result.text.trim().is_empty() {
            record_ocr_history(
                &app,
                cfg.translate.source_lang.clone(),
                cfg.translate.target_lang.clone(),
                result.detected_lang.clone(),
                result.text.clone(),
            );
        }

        if mode == Mode::Translate && !result.text.trim().is_empty() {
            let target = effective_target(
                &cfg.translate.source_lang,
                result.detected_lang.as_deref(),
                &cfg.translate.target_lang,
                &cfg.translate.secondary_lang,
            );
            if target != cfg.translate.target_lang {
                state.update_session(session_id, |s| s.target_lang = target.clone());
                // The popup learned the configured target from `session:start`; tell it which
                // language is really used (a repeated start for the same id only updates it).
                let _ = app.emit(
                    "session:start",
                    SessionStart {
                        session_id,
                        mode,
                        origin: SourceOrigin::Ocr,
                        source_lang: cfg.translate.source_lang.clone(),
                        target_lang: target.clone(),
                        text: None,
                        detected_lang: None,
                        timings: Some(timings),
                    },
                );
            }
            sample.engines = translate(
                &app,
                session_id,
                result.text.clone(),
                cfg.translate.source_lang.clone(),
                target.clone(),
            )
            .await;
            record_translate_history(
                &app,
                session_id,
                SourceOrigin::Ocr,
                cfg.translate.source_lang.clone(),
                target,
                result.detected_lang.clone(),
                result.text,
            );
        }
        state.perf.record(sample);
    });
    // A silent capture has no popup session: it must not abort the one the popup shows.
    if !silent {
        state.replace_session_task(task);
    }
}

/// Start a translation-only session (popup edits, quick input submit, language switch).
pub fn retranslate(app: &AppHandle, text: String, source: String, target: String) -> u64 {
    let state = app.state::<AppState>();
    let cfg = state.config();
    let origin = state
        .session_snapshot()
        .map(|s| s.origin)
        .unwrap_or(SourceOrigin::Ocr);
    let detected = glint_ocr::postprocess::detect_lang(&text);
    let target = effective_target_for_retranslate(
        &source,
        detected.as_deref(),
        &target,
        &cfg.translate.target_lang,
        &cfg.translate.secondary_lang,
    );

    let session_id = state.next_session_id();
    begin_text_session(
        app,
        session_id,
        origin,
        &source,
        &target,
        text.clone(),
        detected.clone(),
    );
    let app2 = app.clone();
    let task = tauri::async_runtime::spawn(async move {
        let engines = translate(
            &app2,
            session_id,
            text.clone(),
            source.clone(),
            target.clone(),
        )
        .await;
        record_translate_history(&app2, session_id, origin, source, target, detected, text);
        let sample = Sample {
            engines,
            ..Default::default()
        };
        app2.state::<AppState>().perf.record(sample);
    });
    state.replace_session_task(task);
    session_id
}

fn begin_session(
    app: &AppHandle,
    session_id: u64,
    mode: Mode,
    origin: SourceOrigin,
    source: &str,
    target: &str,
    timings: Option<CaptureTimings>,
) {
    let state = app.state::<AppState>();
    let mut snapshot = SessionSnapshot::new(session_id, mode, origin, source.into(), target.into());
    snapshot.timings = timings;
    state.set_session(snapshot);
    let _ = app.emit(
        "session:start",
        SessionStart {
            session_id,
            mode,
            origin,
            source_lang: source.into(),
            target_lang: target.into(),
            text: None,
            detected_lang: None,
            timings,
        },
    );
}

fn begin_text_session(
    app: &AppHandle,
    session_id: u64,
    origin: SourceOrigin,
    source: &str,
    target: &str,
    text: String,
    detected_lang: Option<String>,
) {
    let state = app.state::<AppState>();
    let mut snapshot = SessionSnapshot::new(
        session_id,
        Mode::Translate,
        origin,
        source.into(),
        target.into(),
    );
    snapshot.ocr.status = Status::Done;
    snapshot.text = Some(text.clone());
    snapshot.detected_lang = detected_lang.clone();
    state.set_session(snapshot);
    let _ = app.emit(
        "session:start",
        SessionStart {
            session_id,
            mode: Mode::Translate,
            origin,
            source_lang: source.into(),
            target_lang: target.into(),
            text: Some(text),
            detected_lang,
            timings: None,
        },
    );
}

/// Re-run one engine inside the current session (the popup's per-engine "重试").
pub fn retranslate_engine(
    app: &AppHandle,
    session_id: u64,
    engine_id: String,
    text: String,
    source: String,
    target: String,
) {
    let state = app.state::<AppState>();
    if !state.is_current_session(session_id) {
        return;
    }
    let Some((origin, detected)) = state
        .session_snapshot()
        .filter(|s| s.session_id == session_id)
        .map(|s| (s.origin, s.detected_lang))
    else {
        return;
    };
    let app = app.clone();
    // Not tracked as the session task: a retry must not abort the other engines.
    tauri::async_runtime::spawn(async move {
        translate_with(
            &app,
            session_id,
            text.clone(),
            source.clone(),
            target.clone(),
            Some(&engine_id),
        )
        .await;
        record_translate_history(&app, session_id, origin, source, target, detected, text);
    });
}

async fn translate(
    app: &AppHandle,
    session_id: u64,
    text: String,
    source: String,
    target: String,
) -> Vec<EngineSample> {
    translate_with(app, session_id, text, source, target, None).await
}

async fn translate_with(
    app: &AppHandle,
    session_id: u64,
    text: String,
    source: String,
    target: String,
    only_engine: Option<&str>,
) -> Vec<EngineSample> {
    let state = app.state::<AppState>();
    let cfg = state.config();
    let mut engines = Vec::new();
    let selected = cfg.translate.engines.iter().filter(|e| match only_engine {
        Some(id) => e.id == id,
        None => e.enabled,
    });
    for ec in selected {
        let built = if only_engine.is_some() {
            glint_translate::build_retry(ec, &state.http, &state.translate_cache)
        } else {
            glint_translate::build_cached(ec, &state.http, &state.translate_cache)
        };
        match built {
            Ok(engine) => engines.push(engine),
            Err(e) => {
                let name = ec
                    .name
                    .clone()
                    .unwrap_or_else(|| glint_translate::default_name(&ec.kind).to_string());
                emit_tr_error(app, session_id, &ec.id, &name, &e);
            }
        }
    }
    if !engines.is_empty() {
        run_engines(app, session_id, &engines, text, source, target, &cfg).await;
    }
    // What this session's engines did, for the performance stats.
    state
        .update_session(session_id, |s| {
            s.translations
                .iter()
                .map(|t| EngineSample {
                    engine_id: t.engine_id.clone(),
                    engine_name: t.engine_name.clone(),
                    elapsed: t.elapsed_ms.map(|v| v as f64),
                    first_token: t.first_token_ms.map(|v| v as f64),
                    error: t.status == Status::Error,
                    error_code: t.code.map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn run_engines(
    app: &AppHandle,
    session_id: u64,
    engines: &[Box<dyn glint_translate::Translator>],
    text: String,
    source: String,
    target: String,
    cfg: &crate::config::Config,
) {
    let req = TranslateRequest {
        text,
        source_lang: source,
        target_lang: target,
        secondary_lang: Some(cfg.translate.secondary_lang.clone()),
    };
    let app2 = app.clone();
    glint_translate::translate_all(engines, &req, move |ev| {
        on_engine_event(&app2, session_id, ev)
    })
    .await;
}

fn on_engine_event(app: &AppHandle, session_id: u64, ev: EngineEvent) {
    let state = app.state::<AppState>();
    match ev {
        EngineEvent::Start {
            engine_id,
            engine_name,
        } => {
            state.update_session(session_id, |s| {
                let fresh = TranslationState {
                    engine_id: engine_id.clone(),
                    engine_name: engine_name.clone(),
                    status: Status::Pending,
                    text: String::new(),
                    delta_count: 0,
                    message: None,
                    code: None,
                    retry_after_secs: None,
                    elapsed_ms: None,
                    first_token_ms: None,
                    started: Some(Instant::now()),
                };
                // A per-engine retry restarts an existing entry in place.
                match s.translation_mut(&engine_id) {
                    Some(t) => *t = fresh,
                    None => s.translations.push(fresh),
                }
            });
            let _ = app.emit(
                "tr:start",
                TrStart {
                    session_id,
                    engine_id,
                    engine_name,
                },
            );
        }
        EngineEvent::Delta { engine_id, delta } => {
            let seq = state
                .update_session(session_id, |s| {
                    s.translation_mut(&engine_id).map(|t| {
                        t.status = Status::Streaming;
                        if t.first_token_ms.is_none() && !delta.is_empty() {
                            t.first_token_ms = t.started.map(|at| ms(at.elapsed()));
                        }
                        t.text.push_str(&delta);
                        t.delta_count += 1;
                        t.delta_count - 1
                    })
                })
                .flatten();
            // A stale session has no snapshot entry; the popup ignores its events anyway.
            let Some(seq) = seq else { return };
            let _ = app.emit(
                "tr:delta",
                TrDelta {
                    session_id,
                    engine_id,
                    delta,
                    seq,
                },
            );
        }
        EngineEvent::Done {
            engine_id,
            text,
            elapsed_ms,
        } => {
            let first_token_ms = state
                .update_session(session_id, |s| {
                    s.translation_mut(&engine_id).and_then(|t| {
                        t.status = Status::Done;
                        t.text = text.clone();
                        t.elapsed_ms = Some(elapsed_ms);
                        t.first_token_ms
                    })
                })
                .flatten();
            let _ = app.emit(
                "tr:done",
                TrDone {
                    session_id,
                    engine_id,
                    text,
                    elapsed_ms,
                    first_token_ms,
                },
            );
        }
        EngineEvent::Error {
            engine_id,
            message,
            code,
            retry_after_secs,
        } => {
            state.update_session(session_id, |s| {
                if let Some(t) = s.translation_mut(&engine_id) {
                    t.status = Status::Error;
                    t.message = Some(message.clone());
                    t.code = Some(code);
                    t.retry_after_secs = retry_after_secs;
                }
            });
            let _ = app.emit(
                "tr:error",
                TrError {
                    session_id,
                    engine_id,
                    message,
                    code,
                    retry_after_secs,
                },
            );
        }
    }
}

fn emit_tr_error(
    app: &AppHandle,
    session_id: u64,
    engine_id: &str,
    name: &str,
    err: &glint_translate::TranslateError,
) {
    on_engine_event(
        app,
        session_id,
        EngineEvent::Start {
            engine_id: engine_id.into(),
            engine_name: name.into(),
        },
    );
    on_engine_event(
        app,
        session_id,
        EngineEvent::Error {
            engine_id: engine_id.into(),
            message: err.user_message(),
            code: err.code(),
            retry_after_secs: err.retry_after().map(|d| d.as_secs().max(1)),
        },
    );
}

/// One short line for the popup; details stay in the log.
fn ocr_user_message(e: &anyhow::Error) -> String {
    match e.downcast_ref::<glint_ocr::OcrError>() {
        Some(glint_ocr::OcrError::Load(_)) => "识别模型加载失败，请尝试重新安装 Glint".into(),
        Some(glint_ocr::OcrError::Unsupported) => "当前识别引擎不可用，请在设置中切换".into(),
        _ => "文字识别失败".into(),
    }
}

/// If the text is already in the target language, translate into the secondary language
/// instead (e.g. Chinese text with target zh-Hans → English). With source "auto" that is
/// decided by the language OCR detected; an explicitly chosen source is the user's word for
/// what the text is, so a mismatching guess must not override the chosen pair.
pub fn effective_target(
    source: &str,
    detected: Option<&str>,
    target: &str,
    secondary: &str,
) -> String {
    let primary = |code: &str| code.split('-').next().unwrap_or(code).to_ascii_lowercase();
    if secondary.trim().is_empty() || glint_translate::langs::is_auto(secondary) {
        return target.to_string();
    }
    let already_target = if glint_translate::langs::is_auto(source) {
        detected.is_some_and(|d| primary(d) == primary(target))
    } else {
        glint_translate::langs::same_lang(source, target)
    };
    if already_target {
        secondary.to_string()
    } else {
        target.to_string()
    }
}

/// Bidirectional version of [`effective_target`] for `retranslate` (quick input & edits):
/// when `source == "auto"` and the detected language already matches `target`, flips between
/// the configured primary (`cfg_target`) and secondary (`cfg_secondary`) languages.
pub fn effective_target_for_retranslate(
    source: &str,
    detected: Option<&str>,
    target: &str,
    cfg_target: &str,
    cfg_secondary: &str,
) -> String {
    let fallback = if glint_translate::langs::same_lang(target, cfg_target) {
        cfg_secondary
    } else {
        cfg_target
    };
    effective_target(source, detected, target, fallback)
}

#[cfg(test)]
mod tests {
    use super::{effective_target, effective_target_for_retranslate, format_silent_ocr_success};

    #[test]
    fn flips_to_secondary_when_source_is_target() {
        let auto = |d, t, s| effective_target("auto", d, t, s);
        assert_eq!(auto(Some("zh"), "zh-Hans", "en"), "en");
        assert_eq!(auto(Some("en"), "zh-Hans", "en"), "zh-Hans");
        assert_eq!(auto(None, "zh-Hans", "en"), "zh-Hans");
        assert_eq!(auto(Some("en"), "en", "zh-Hans"), "zh-Hans");
        assert_eq!(auto(Some("zh"), "zh-Hans", ""), "zh-Hans");
    }

    #[test]
    fn explicit_source_is_not_overridden_by_detection() {
        // Kanji-only Japanese is detected as "zh", but the user said it is Japanese.
        assert_eq!(
            effective_target("ja", Some("zh"), "zh-Hans", "en"),
            "zh-Hans"
        );
        assert_eq!(effective_target("zh-Hans", None, "zh-Hans", "en"), "en");
        assert_eq!(
            effective_target("zh-Hant", None, "zh-Hans", "en"),
            "zh-Hans"
        );
    }

    #[test]
    fn retranslate_flips_bidirectionally_between_primary_and_secondary() {
        // First Chinese input flips zh-Hans -> en.
        assert_eq!(
            effective_target_for_retranslate("auto", Some("zh"), "zh-Hans", "zh-Hans", "en"),
            "en"
        );
        // Subsequent English input while target is still en flips back en -> zh-Hans.
        assert_eq!(
            effective_target_for_retranslate("auto", Some("en"), "en", "zh-Hans", "en"),
            "zh-Hans"
        );
        // Japanese input while target is en stays en.
        assert_eq!(
            effective_target_for_retranslate("auto", Some("ja"), "en", "zh-Hans", "en"),
            "en"
        );
        // Manual explicit source is never overridden.
        assert_eq!(
            effective_target_for_retranslate("ja", Some("zh"), "zh-Hans", "zh-Hans", "en"),
            "zh-Hans"
        );
    }

    #[test]
    fn formats_silent_ocr_toast_copy() {
        assert_eq!(
            format_silent_ocr_success("Hello\nworld", false),
            "已复制 10 字 · Hello world"
        );
        assert_eq!(
            format_silent_ocr_success("Hello\nworld", true),
            "Copied 10 chars · Hello world"
        );
    }
}
