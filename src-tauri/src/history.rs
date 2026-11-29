//! Lightweight rolling translation & OCR history persisted as JSON next to `config.json`.
//!
//! No SQLite or external database: keeps a bounded ring buffer (`VecDeque`, default 100
//! entries) written atomically to `%APPDATA%\Glint\history.json`, matching `perf.rs`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::session::{Mode, SourceOrigin};

/// Upper bound per stored text field (bytes) so a huge accidental selection cannot bloat disk.
const MAX_TEXT_BYTES: usize = 16 * 1024;
const MAX_LIMIT: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HistoryTranslation {
    pub engine_id: String,
    pub engine_name: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: u64,
    /// Unix timestamp in seconds.
    pub at: u64,
    pub mode: Mode,
    #[serde(default)]
    pub origin: SourceOrigin,
    pub source_lang: String,
    pub target_lang: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_lang: Option<String>,
    pub text: String,
    #[serde(default)]
    pub translations: Vec<HistoryTranslation>,
}

/// Input payload for [`History::record`].
#[derive(Debug, Clone)]
pub struct NewHistoryEntry {
    pub mode: Mode,
    pub origin: SourceOrigin,
    pub source_lang: String,
    pub target_lang: String,
    pub detected_lang: Option<String>,
    pub text: String,
    pub translations: Vec<HistoryTranslation>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Store {
    next_id: u64,
    entries: VecDeque<HistoryEntry>,
}

pub struct History {
    path: PathBuf,
    store: Mutex<Store>,
}

impl History {
    pub fn load(path: PathBuf) -> Self {
        let mut store = std::fs::read(&path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Store>(&raw).ok())
            .unwrap_or_default();
        // Ensure `next_id` is always strictly greater than any existing entry id.
        let max_id = store.entries.iter().map(|e| e.id).max().unwrap_or(0);
        if store.next_id <= max_id {
            store.next_id = max_id + 1;
        }
        Self {
            path,
            store: Mutex::new(store),
        }
    }

    /// Appends `entry` (or refreshes the newest entry in place when source & language pair
    /// match), keeping at most `max_entries` items.
    pub fn record(&self, max_entries: usize, entry: NewHistoryEntry) {
        let text = truncate_utf8(entry.text.trim(), MAX_TEXT_BYTES);
        if text.is_empty() {
            return;
        }
        let limit = max_entries.clamp(1, MAX_LIMIT);
        let translations: Vec<HistoryTranslation> = entry
            .translations
            .into_iter()
            .filter_map(|t| {
                let body = truncate_utf8(t.text.trim(), MAX_TEXT_BYTES);
                if body.is_empty() {
                    None
                } else {
                    Some(HistoryTranslation {
                        engine_id: t.engine_id,
                        engine_name: t.engine_name,
                        text: body,
                    })
                }
            })
            .collect();

        // For translation sessions, skip saving if no engine succeeded (e.g. offline error).
        if entry.mode == Mode::Translate && translations.is_empty() {
            return;
        }

        let mut store = self.store.lock().unwrap_or_else(|p| p.into_inner());
        let ts = now_secs();

        // Deduplicate against the latest entry so retries/re-triggers don't spam history.
        if let Some(last) = store.entries.back_mut() {
            if last.mode == entry.mode
                && last.source_lang == entry.source_lang
                && last.target_lang == entry.target_lang
                && last.text == text
            {
                last.at = ts;
                last.origin = entry.origin;
                last.detected_lang = entry.detected_lang;
                last.translations = translations;
                self.persist(&store);
                return;
            }
        }

        let id = store.next_id.max(1);
        store.next_id = id + 1;
        store.entries.push_back(HistoryEntry {
            id,
            at: ts,
            mode: entry.mode,
            origin: entry.origin,
            source_lang: entry.source_lang,
            target_lang: entry.target_lang,
            detected_lang: entry.detected_lang,
            text,
            translations,
        });
        while store.entries.len() > limit {
            store.entries.pop_front();
        }
        self.persist(&store);
    }

    /// Returns all entries, newest first.
    pub fn list(&self) -> Vec<HistoryEntry> {
        let store = self.store.lock().unwrap_or_else(|p| p.into_inner());
        store.entries.iter().rev().cloned().collect()
    }

    pub fn get(&self, id: u64) -> Option<HistoryEntry> {
        let store = self.store.lock().unwrap_or_else(|p| p.into_inner());
        store.entries.iter().find(|e| e.id == id).cloned()
    }

    pub fn delete(&self, id: u64) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|p| p.into_inner());
        let before = store.entries.len();
        store.entries.retain(|e| e.id != id);
        let removed = store.entries.len() != before;
        if removed {
            self.persist(&store);
        }
        removed
    }

    pub fn clear(&self) {
        let mut store = self.store.lock().unwrap_or_else(|p| p.into_inner());
        if store.entries.is_empty() {
            return;
        }
        store.entries.clear();
        self.persist(&store);
    }

    /// Shrinks the retained history immediately when the user lowers `history.max_entries`.
    pub fn set_limit(&self, max_entries: usize) {
        let limit = max_entries.clamp(1, MAX_LIMIT);
        let mut store = self.store.lock().unwrap_or_else(|p| p.into_inner());
        if store.entries.len() <= limit {
            return;
        }
        while store.entries.len() > limit {
            store.entries.pop_front();
        }
        self.persist(&store);
    }

    fn persist(&self, store: &Store) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let Ok(json) = serde_json::to_vec(store) else {
            return;
        };
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "glint-history-test-{}-{}-{name}.json",
            std::process::id(),
            now_secs()
        ))
    }

    fn sample(text: &str, out: &str) -> NewHistoryEntry {
        NewHistoryEntry {
            mode: Mode::Translate,
            origin: SourceOrigin::Selection,
            source_lang: "auto".into(),
            target_lang: "zh-Hans".into(),
            detected_lang: Some("en".into()),
            text: text.into(),
            translations: vec![HistoryTranslation {
                engine_id: "google".into(),
                engine_name: "Google 翻译".into(),
                text: out.into(),
            }],
        }
    }

    #[test]
    fn records_dedups_evicts_and_persists() {
        let path = temp_path("ring");
        let _ = std::fs::remove_file(&path);
        let h = History::load(path.clone());

        h.record(2, sample("hello", "你好"));
        h.record(2, sample("hello", "您好")); // dedup refreshes latest
        assert_eq!(h.list().len(), 1);
        assert_eq!(h.list()[0].translations[0].text, "您好");

        h.record(2, sample("world", "世界"));
        h.record(2, sample("rust", "锈"));
        let items = h.list();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "rust");
        assert_eq!(items[1].text, "world");

        // Persists across reload.
        let reloaded = History::load(path.clone());
        assert_eq!(reloaded.list().len(), 2);
        assert_eq!(reloaded.list()[0].text, "rust");

        assert!(reloaded.delete(items[0].id));
        assert_eq!(reloaded.list().len(), 1);
        reloaded.clear();
        assert!(reloaded.list().is_empty());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn skips_empty_and_failed_translate_entries() {
        let path = temp_path("skip");
        let _ = std::fs::remove_file(&path);
        let h = History::load(path.clone());

        h.record(10, sample("   ", "空"));
        h.record(10, sample("hello", "   "));
        assert!(h.list().is_empty());

        // OCR-only entry without translations IS recorded.
        h.record(
            10,
            NewHistoryEntry {
                mode: Mode::Ocr,
                origin: SourceOrigin::Ocr,
                source_lang: "auto".into(),
                target_lang: "zh-Hans".into(),
                detected_lang: Some("zh".into()),
                text: "识别文字".into(),
                translations: Vec::new(),
            },
        );
        assert_eq!(h.list().len(), 1);
        assert_eq!(h.list()[0].mode, Mode::Ocr);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn truncates_utf8_cleanly_at_char_boundary() {
        let s = "你好世界";
        // Each CJK char is 3 bytes; max 7 bytes must land at byte 6 ("你好").
        assert_eq!(truncate_utf8(s, 7), "你好");
    }
}
