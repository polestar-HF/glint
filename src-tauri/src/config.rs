//! Persisted user configuration (`%APPDATA%\Glint\config.json`). Defaults match `ui/src/lib/engines.ts`.

use std::path::{Path, PathBuf};

use glint_translate::EngineConfig;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct Config {
    pub general: General,
    pub hotkeys: Hotkeys,
    pub ocr: Ocr,
    pub translate: Translate,
    pub ui: Ui,
    pub overlay: Overlay,
    pub history: HistoryConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct General {
    pub ui_language: String,
    pub autostart: bool,
    pub check_updates: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            ui_language: "zh-CN".into(),
            autostart: false,
            check_updates: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HistoryConfig {
    pub enabled: bool,
    pub max_entries: usize,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_entries: 100,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Hotkeys {
    pub translate: String,
    pub ocr: String,
    pub silent_ocr: String,
    pub selection: String,
    pub input: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            translate: "Alt+Q".into(),
            ocr: "Alt+W".into(),
            silent_ocr: "Alt+Shift+W".into(),
            selection: "Alt+E".into(),
            input: "Alt+T".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Ocr {
    /// "paddle" | "windows"
    pub engine: String,
    pub merge_lines: bool,
    pub idle_unload_secs: u64,
}

impl Default for Ocr {
    fn default() -> Self {
        Self {
            engine: "paddle".into(),
            merge_lines: true,
            idle_unload_secs: 900,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Translate {
    pub source_lang: String,
    pub target_lang: String,
    pub secondary_lang: String,
    pub engines: Vec<EngineConfig>,
}

impl Default for Translate {
    fn default() -> Self {
        Self {
            source_lang: "auto".into(),
            target_lang: "zh-Hans".into(),
            secondary_lang: "en".into(),
            engines: glint_translate::default_engines(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Ui {
    /// "system" | "light" | "dark"
    pub theme: String,
    pub font_size: u32,
    pub accent: String,
    pub close_on_blur: bool,
    /// Show capture / OCR / first-token timings in the popup.
    pub show_timings: bool,
    pub popup_idle_destroy_secs: u64,
}

impl Default for Ui {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            font_size: 14,
            accent: "#0E8CB8".into(),
            close_on_blur: false,
            show_timings: false,
            popup_idle_destroy_secs: 600,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Overlay {
    pub snap_windows: bool,
    pub magnifier: bool,
}

impl Default for Overlay {
    fn default() -> Self {
        Self {
            snap_windows: true,
            magnifier: true,
        }
    }
}

impl Ui {
    /// Accent as 0xRRGGBB; falls back to the default on malformed input.
    pub fn accent_rgb(&self) -> u32 {
        let hex = self.accent.trim().trim_start_matches('#');
        if hex.len() == 6 {
            if let Ok(v) = u32::from_str_radix(hex, 16) {
                return v;
            }
        }
        0x0E8CB8
    }
}

pub fn config_path(config_dir: &Path) -> PathBuf {
    config_dir.join("config.json")
}

/// Load config, falling back to defaults when missing or unreadable (a broken file is kept
/// aside as `config.json.bak` so the user's keys are not silently lost).
///
/// Decrypts DPAPI-protected API keys into memory; on Windows, legacy plaintext keys are
/// migrated to DPAPI on disk automatically.
pub fn load(path: &Path) -> Config {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(_) => return Config::default(),
    };
    match parse_config(&raw) {
        Ok(mut cfg) => {
            let stats = crate::secrets::decrypt_config(&mut cfg);
            if stats.unreadable > 0 {
                log::warn!(
                    "{} DPAPI-protected API secret(s) could not be decrypted and were cleared",
                    stats.unreadable
                );
            }
            #[cfg(windows)]
            if stats.migrated_plaintext > 0 {
                log::info!(
                    "migrating {} plaintext API secret(s) to Windows DPAPI",
                    stats.migrated_plaintext
                );
                if let Err(e) = save(path, &cfg) {
                    log::warn!("failed to persist DPAPI-migrated config: {e}");
                }
            }
            #[cfg(not(windows))]
            let _ = stats.migrated_plaintext;
            cfg
        }
        Err(e) => {
            log::warn!("config parse failed ({e}); using defaults");
            let _ = std::fs::copy(path, path.with_extension("json.bak"));
            Config::default()
        }
    }
}

fn parse_config(raw: &str) -> Result<Config, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(raw)?;
    let mut cfg: Config = serde_json::from_value(val.clone())?;
    clear_upgraded_hotkey_collisions(&mut cfg.hotkeys, &val);
    merge_new_engines(&mut cfg);
    Ok(cfg)
}

/// When upgrading from an older config that did not have `selection` or `input` hotkeys,
/// clear a newly filled default if it collides with one of the user's existing bindings.
fn clear_upgraded_hotkey_collisions(hk: &mut Hotkeys, raw: &serde_json::Value) {
    let raw_hk = raw.get("hotkeys").and_then(|v| v.as_object());
    let has_selection = raw_hk.is_some_and(|m| m.contains_key("selection"));
    let has_input = raw_hk.is_some_and(|m| m.contains_key("input"));
    let existing = [
        hk.translate.as_str(),
        hk.ocr.as_str(),
        hk.silent_ocr.as_str(),
    ];
    let collides = |chord: &str, list: &[&str]| {
        !chord.trim().is_empty()
            && list
                .iter()
                .any(|other| !other.trim().is_empty() && other.eq_ignore_ascii_case(chord))
    };
    if !has_selection && collides(&hk.selection, &existing) {
        log::info!(
            "cleared default selection hotkey '{}' due to existing user binding",
            hk.selection
        );
        hk.selection.clear();
    }
    let existing_plus_sel = [
        hk.translate.as_str(),
        hk.ocr.as_str(),
        hk.silent_ocr.as_str(),
        hk.selection.as_str(),
    ];
    if !has_input && collides(&hk.input, &existing_plus_sel) {
        log::info!(
            "cleared default input hotkey '{}' due to existing user binding",
            hk.input
        );
        hk.input.clear();
    }
}

/// Write atomically (temp file + rename) so a crash never leaves a truncated config.
/// Non-empty engine secrets are encrypted with Windows DPAPI before hitting disk.
pub fn save(path: &Path, cfg: &Config) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let disk_cfg = crate::secrets::encrypt_config(cfg);
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_vec_pretty(&disk_cfg).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

/// Engines added in newer versions appear (disabled) in existing configs.
fn merge_new_engines(cfg: &mut Config) {
    for def in glint_translate::default_engines() {
        if !cfg.translate.engines.iter().any(|e| e.kind == def.kind) {
            cfg.translate.engines.push(EngineConfig {
                enabled: false,
                ..def
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_config_fills_defaults() {
        let cfg = parse_config(r#"{"ui":{"fontSize":16}}"#).unwrap();
        assert_eq!(cfg.ui.font_size, 16);
        assert_eq!(cfg.ui.theme, "system");
        assert!(cfg.general.check_updates);
        assert!(cfg.history.enabled);
        assert_eq!(cfg.history.max_entries, 100);
        assert_eq!(cfg.hotkeys.translate, "Alt+Q");
        assert_eq!(cfg.hotkeys.selection, "Alt+E");
        assert_eq!(cfg.hotkeys.input, "Alt+T");
    }

    #[test]
    fn upgrade_clears_new_hotkey_if_user_already_uses_it() {
        let cfg = parse_config(r#"{"hotkeys":{"translate":"Alt+E","ocr":"Alt+T"}}"#).unwrap();
        assert_eq!(cfg.hotkeys.translate, "Alt+E");
        assert_eq!(cfg.hotkeys.ocr, "Alt+T");
        assert_eq!(cfg.hotkeys.selection, "");
        assert_eq!(cfg.hotkeys.input, "");
    }

    #[test]
    fn accent_parsing() {
        let mut ui = Ui {
            accent: "#ff8800".into(),
            ..Ui::default()
        };
        assert_eq!(ui.accent_rgb(), 0xFF8800);
        ui.accent = "nope".into();
        assert_eq!(ui.accent_rgb(), 0x0E8CB8);
    }
}
