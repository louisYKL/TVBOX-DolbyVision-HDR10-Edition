//! Rust settings, history and favorites persistence on top of the atomic store.
//! Operations are blocking host work and belong on the application's CPU/I/O
//! worker, not its render thread. Legacy Room/Hawk import is a separate migration.

use crate::store::{JsonStore, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

pub const MAX_LIBRARY_ENTRIES: usize = 4096;
pub const MAX_LIBRARY_PAGE: usize = 100;
const MAX_BACKUP_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    pub history_imported: usize,
    pub favorites_imported: usize,
    pub settings_imported: usize,
    pub active_source_imported: bool,
    pub skipped_records: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryRecord {
    pub source: String,
    pub id: String,
    pub title: String,
    pub poster: String,
    pub position_ms: u64,
    /// Legacy selected episode index (`playIndex`).
    pub play_index: u64,
    pub duration_ms: u64,
    pub updated_at_ms: u64,
    /// Legacy selected playback line (Room `playFlag`).
    pub play_flag: String,
    /// Legacy note attached to a history row (Room `playNote`).
    pub play_note: String,
    /// Legacy per item player configuration JSON (Room `playerCfg`).
    pub player_cfg: String,
    /// Legacy episode ordering flag (Room `reverseSort`).
    pub reverse_sort: bool,
}
impl LibraryRecord {
    fn validate(&self) -> Result<(), StoreError> {
        if !valid_key(&self.source) || !valid_key(&self.id) {
            return Err(StoreError::InvalidName);
        }
        if self.title.len() > 4096
            || self.poster.len() > 8192
            || self.play_flag.len() > 1024
            || self.play_note.len() > 4096
            || self.player_cfg.len() > 8192
        {
            return Err(StoreError::TooLarge);
        }
        Ok(())
    }
    fn fields(self) -> Map<String, Value> {
        [
            ("source", Value::String(self.source)),
            ("id", Value::String(self.id)),
            ("title", Value::String(self.title)),
            ("poster", Value::String(self.poster)),
            ("position_ms", Value::from(self.position_ms)),
            ("play_index", Value::from(self.play_index)),
            ("duration_ms", Value::from(self.duration_ms)),
            ("updated_at_ms", Value::from(self.updated_at_ms)),
            ("play_flag", Value::String(self.play_flag)),
            ("play_note", Value::String(self.play_note)),
            ("player_cfg", Value::String(self.player_cfg)),
            ("reverse_sort", Value::Bool(self.reverse_sort)),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
    }
    fn from_value(value: &Value) -> Result<Self, StoreError> {
        let string = |key| {
            value
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or(StoreError::InvalidDocument)
        };
        let integer = |key| {
            value
                .get(key)
                .and_then(Value::as_u64)
                .ok_or(StoreError::InvalidDocument)
        };
        let optional_string = |key| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let record = Self {
            source: string("source")?,
            id: string("id")?,
            title: string("title")?,
            poster: string("poster")?,
            position_ms: integer("position_ms")?,
            play_index: value.get("play_index").and_then(Value::as_u64).unwrap_or(0),
            duration_ms: integer("duration_ms")?,
            updated_at_ms: integer("updated_at_ms")?,
            play_flag: optional_string("play_flag"),
            play_note: optional_string("play_note"),
            player_cfg: optional_string("player_cfg"),
            reverse_sort: value
                .get("reverse_sort")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        record.validate()?;
        Ok(record)
    }
}
fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 1024 && !key.chars().any(char::is_control)
}
fn root(document: &mut Value) -> Result<&mut Map<String, Value>, StoreError> {
    let root = document
        .as_object_mut()
        .ok_or(StoreError::InvalidDocument)?;
    if root
        .get("schema_version")
        .is_some_and(|version| version.as_u64() != Some(1))
    {
        return Err(StoreError::InvalidDocument);
    }
    root.insert("schema_version".into(), Value::from(1));
    Ok(root)
}
fn entries<'a>(
    root: &'a mut Map<String, Value>,
    collection: &str,
) -> Result<&'a mut Vec<Value>, StoreError> {
    let value = root
        .entry(collection.to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    let array = value.as_array_mut().ok_or(StoreError::InvalidDocument)?;
    if array.len() > MAX_LIBRARY_ENTRIES {
        return Err(StoreError::TooLarge);
    }
    Ok(array)
}

#[derive(Clone)]
pub struct UserStateStore {
    store: JsonStore,
}
impl UserStateStore {
    pub fn open(directory: impl AsRef<Path>) -> Result<Self, StoreError> {
        Ok(Self {
            store: JsonStore::open(directory, "rust-user-state.json", crate::MAX_DOCUMENT)?,
        })
    }
    pub fn set_setting(&self, key: &str, value: Value) -> Result<(), StoreError> {
        self.set_settings(vec![(key.to_owned(), value)])
    }
    /// Return whether the Rust state document already exists. This is used to
    /// make legacy imports one time and never overwrite an active state.
    pub fn has_data(&self) -> Result<bool, StoreError> {
        Ok(self.store.read()?.is_some())
    }
    /// Seed the settings that the legacy application exposes. Existing user
    /// values win, so this is safe to call at every startup.
    pub fn ensure_defaults(&self) -> Result<(), StoreError> {
        self.store.update(|document| {
            let root = root(document)?;
            let settings = root
                .entry("settings".to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            let settings = settings
                .as_object_mut()
                .ok_or(StoreError::InvalidDocument)?;
            let defaults = [
                ("api_url", Value::String(String::new())),
                ("epg_url", Value::String(String::new())),
                ("doh_url", Value::String(String::new())),
                ("doh_json", Value::String(String::new())),
                ("home_api", Value::String(String::new())),
                ("default_parse", Value::String(String::new())),
                ("parse_webview", Value::Bool(true)),
                ("play_type", Value::from(0)),
                ("history_num", Value::from(0)),
                ("search_view", Value::from(0)),
                ("search_sources", Value::Array(Vec::new())),
                ("api_history", Value::Array(Vec::new())),
                ("live_api_history", Value::Array(Vec::new())),
                ("epg_history", Value::Array(Vec::new())),
                ("home_rec", Value::from(0)),
                ("home_rec_style", Value::Bool(false)),
                ("live_play_type", Value::from(0)),
                ("live_group_index", Value::from(0)),
                ("live_channel_reverse", Value::Bool(false)),
                ("live_cross_group", Value::Bool(false)),
                ("live_connect_timeout", Value::from(10)),
                ("live_show_net_speed", Value::Bool(false)),
                ("live_show_time", Value::Bool(true)),
                ("play_time_step", Value::from(30)),
                ("downmix", Value::Bool(true)),
                ("show_preview", Value::Bool(true)),
                // Keep the Rust spelling while retaining the legacy Java
                // preference name as an import alias below.  Fast search was
                // enabled by default in the original TVBox client.
                ("m3u8_pure", Value::Bool(false)),
                ("fast_search", Value::Bool(true)),
                ("multi_line", Value::Bool(false)),
                ("play_scale", Value::from(0)),
                ("play_render", Value::from(1)),
                ("audio_passthrough", Value::Bool(false)),
                ("subtitle_text_size", Value::from(22)),
                ("subtitle_time_delay", Value::from(0)),
                ("remote_tvbox_host", Value::String(String::new())),
                ("player_is_live", Value::Bool(false)),
                ("live_web_header", Value::String(String::new())),
                ("wallpaper", Value::String(String::new())),
                // Android's legacy screen display setting stores View.GONE or
                // View.VISIBLE, with GONE as the original default.
                ("screen_display", Value::from(8)),
                ("DEFAULT_LOAD_LIVE", Value::Bool(false)),
                ("debug", Value::Bool(false)),
            ];
            for (key, value) in defaults {
                settings.entry(key.to_owned()).or_insert(value);
            }
            // Hawk and SharedPreferences exports commonly encode booleans as
            // 0/1 numbers. Normalize those legacy values once so every
            // runtime consumer sees the same JSON boolean representation.
            for key in [
                "parse_webview",
                "home_rec_style",
                "live_channel_reverse",
                "live_cross_group",
                "live_show_net_speed",
                "live_show_time",
                "downmix",
                "show_preview",
                "fast_search",
                "multi_line",
                "audio_passthrough",
                "DEFAULT_LOAD_LIVE",
                "debug",
                "player_is_live",
            ] {
                if let Some(value) = settings.get_mut(key) {
                    if let Some(number) = value.as_u64() {
                        *value = Value::Bool(number != 0);
                    }
                }
            }
            Ok(())
        })
    }
    /// Related keys (e.g. Rust and legacy live URL aliases) publish together.
    pub fn set_settings(&self, values: Vec<(String, Value)>) -> Result<(), StoreError> {
        if values.iter().any(|(key, _)| !valid_key(key)) {
            return Err(StoreError::InvalidName);
        }
        self.store.update(|document| {
            let settings = root(document)?
                .entry("settings".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            settings
                .as_object_mut()
                .ok_or(StoreError::InvalidDocument)?
                .extend(values);
            Ok(())
        })
    }
    pub fn setting(&self, key: &str) -> Result<Option<Value>, StoreError> {
        Ok(self.store.read()?.and_then(|document| {
            document
                .get("settings")
                .and_then(|settings| settings.get(key))
                .cloned()
        }))
    }
    pub fn activate_source(&self, source: &str) -> Result<(), StoreError> {
        if !valid_key(source) {
            return Err(StoreError::InvalidName);
        }
        self.store.update(|document| {
            root(document)?.insert("active_source".into(), Value::String(source.to_string()));
            Ok(())
        })
    }
    pub fn active_source(&self) -> Result<Option<String>, StoreError> {
        Ok(self.store.read()?.and_then(|document| {
            document
                .get("active_source")
                .and_then(Value::as_str)
                .map(str::to_string)
        }))
    }

    /// Write a self contained, versioned backup. The destination is replaced
    /// from a synced temporary file and is bounded so malformed input cannot
    /// exhaust memory.
    pub fn export_backup(&self, destination: impl AsRef<Path>) -> Result<(), StoreError> {
        let document = self
            .store
            .read()?
            .unwrap_or_else(|| Value::Object(Map::new()));
        let backup = serde_json::json!({
            "format": "tvbox-rust-backup",
            "version": 1,
            "state": document,
        });
        write_bounded_json(destination.as_ref(), &backup)
    }

    /// Restore a backup produced by `export_backup`, or a compatible legacy
    /// JSON export. Validation happens before the atomic store update.
    pub fn restore_backup(&self, source: impl AsRef<Path>) -> Result<MigrationReport, StoreError> {
        let value = read_bounded_json(source.as_ref())?;
        let mut state = value.get("state").cloned().unwrap_or(value);
        if let Some(object) = state.as_object_mut() {
            object.insert("schema_version".into(), Value::from(1));
        }
        let report = validate_and_report(&state)?;
        self.store.write(&state)?;
        Ok(report)
    }

    /// Import the JSON representation emitted by older TVBox tools. Legacy
    /// names such as `key`, `vod_id`, `name`, `pic`, `playIndex` and
    /// `playFlag` are accepted and mapped to the Rust state model.
    pub fn import_legacy_json(
        &self,
        source: impl AsRef<Path>,
    ) -> Result<MigrationReport, StoreError> {
        let value = read_bounded_json(source.as_ref())?;
        let mut report = MigrationReport::default();
        let mut history = Vec::new();
        let mut favorites = Vec::new();
        let mut settings = Vec::new();
        let mut active_source = None;
        collect_legacy(
            &value,
            &mut history,
            &mut favorites,
            &mut settings,
            &mut active_source,
            &mut report,
        );
        self.store.update(|document| {
            let root = root(document)?;
            {
                let history_values = entries(root, "history")?;
                for record in history {
                    if let Ok(record) = record {
                        history_values.retain(|item| {
                            item["source"].as_str() != Some(record.source.as_str())
                                || item["id"].as_str() != Some(record.id.as_str())
                        });
                        history_values.insert(0, Value::Object(record.fields()));
                        report.history_imported += 1;
                    } else {
                        report.skipped_records += 1;
                    }
                }
                history_values.truncate(MAX_LIBRARY_ENTRIES);
            }
            {
                let favorite_values = entries(root, "favorites")?;
                for record in favorites {
                    if let Ok(record) = record {
                        if !favorite_values.iter().any(|item| {
                            item["source"].as_str() == Some(record.source.as_str())
                                && item["id"].as_str() == Some(record.id.as_str())
                        }) {
                            favorite_values.push(Value::Object(record.fields()));
                            report.favorites_imported += 1;
                        }
                    } else {
                        report.skipped_records += 1;
                    }
                }
                favorite_values.truncate(MAX_LIBRARY_ENTRIES);
            }
            if !settings.is_empty() {
                let target = root
                    .entry("settings")
                    .or_insert_with(|| Value::Object(Map::new()));
                let target = target.as_object_mut().ok_or(StoreError::InvalidDocument)?;
                for (key, value) in settings.drain(..) {
                    if valid_key(&key) {
                        target.insert(key, value);
                        report.settings_imported += 1;
                    }
                }
            }
            if let Some(source) = active_source.take() {
                if valid_key(&source) {
                    root.insert("active_source".into(), Value::String(source));
                    report.active_source_imported = true;
                }
            }
            Ok(())
        })?;
        Ok(report)
    }
    /// Import the first valid JSON export found in an application directory.
    /// The Rust state is never replaced after it has been created.
    pub fn import_legacy_directory(
        &self,
        directory: impl AsRef<Path>,
    ) -> Result<MigrationReport, StoreError> {
        if self
            .setting("legacy_imported")?
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
        {
            return Ok(MigrationReport::default());
        }
        const CANDIDATES: &[&str] = &[
            "tvbox-user-state.json",
            "tvbox-sqlite-export.json",
            "tvbox-hawk-export.json",
            "tvbox-state.json",
            "tvbox.json",
            "user_state.json",
            "settings.json",
            "backup.json",
        ];
        let mut total = MigrationReport::default();
        for name in CANDIDATES {
            let path = directory.as_ref().join(name);
            if path.is_file() {
                if let Ok(report) = self.import_legacy_json(&path) {
                    total.history_imported += report.history_imported;
                    total.favorites_imported += report.favorites_imported;
                    total.settings_imported += report.settings_imported;
                    total.skipped_records += report.skipped_records;
                    total.active_source_imported |= report.active_source_imported;
                }
            }
        }
        if total.history_imported > 0
            || total.favorites_imported > 0
            || total.settings_imported > 0
            || total.active_source_imported
        {
            self.set_setting("legacy_imported", Value::Bool(true))?;
        }
        Ok(total)
    }
    pub fn history(&self, source: &str, id: &str) -> Result<Option<LibraryRecord>, StoreError> {
        self.lookup("history", source, id)
    }
    pub fn favorite(&self, source: &str, id: &str) -> Result<Option<LibraryRecord>, StoreError> {
        self.lookup("favorites", source, id)
    }
    fn lookup(
        &self,
        collection: &str,
        source: &str,
        id: &str,
    ) -> Result<Option<LibraryRecord>, StoreError> {
        if !valid_key(source) || !valid_key(id) {
            return Err(StoreError::InvalidName);
        }
        let Some(document) = self.store.read()? else {
            return Ok(None);
        };
        let Some(items) = document.get(collection) else {
            return Ok(None);
        };
        let items = items.as_array().ok_or(StoreError::InvalidDocument)?;
        if items.len() > MAX_LIBRARY_ENTRIES {
            return Err(StoreError::TooLarge);
        }
        items
            .iter()
            .find(|item| item["source"].as_str() == Some(source) && item["id"].as_str() == Some(id))
            .map(LibraryRecord::from_value)
            .transpose()
    }
    pub fn record_history(&self, record: LibraryRecord) -> Result<(), StoreError> {
        self.upsert("history", record, true, None)
    }
    /// Insert/update and retain the newest entries in a single atomic write.
    /// A full old history must not prevent recording a new item before trimming.
    pub fn record_history_with_limit(
        &self,
        record: LibraryRecord,
        limit: usize,
    ) -> Result<(), StoreError> {
        if limit == 0 || limit > MAX_LIBRARY_ENTRIES {
            return Err(StoreError::TooLarge);
        }
        self.upsert("history", record, true, Some(limit))
    }
    /// The legacy setting is an index into 30/50/100. Changing it immediately
    /// trims history and saves the setting together, never favorites or drafts.
    pub fn set_history_retention(&self, index: u64) -> Result<(), StoreError> {
        let limit = match index {
            0 => 30,
            1 => 50,
            2 => 100,
            _ => return Err(StoreError::InvalidDocument),
        };
        self.store.update(|document| {
            let root = root(document)?;
            let settings = root
                .entry("settings".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            settings
                .as_object_mut()
                .ok_or(StoreError::InvalidDocument)?
                .insert("history_num".into(), Value::from(index));
            entries(root, "history")?.truncate(limit);
            Ok(())
        })
    }
    pub fn trim_history(&self, limit: usize) -> Result<(), StoreError> {
        if limit == 0 || limit > MAX_LIBRARY_ENTRIES {
            return Err(StoreError::TooLarge);
        }
        self.store.update(|document| {
            let array = entries(root(document)?, "history")?;
            array.truncate(limit);
            Ok(())
        })
    }
    pub fn add_favorite(&self, record: LibraryRecord) -> Result<(), StoreError> {
        self.upsert("favorites", record, false, None)
    }
    /// One atomic update: membership is keyed by both source and video ID, not
    /// by a paginated screen. Returns the resulting membership.
    pub fn toggle_favorite(&self, record: LibraryRecord) -> Result<bool, StoreError> {
        record.validate()?;
        let mut added = false;
        self.store.update(|document| {
            let array = entries(root(document)?, "favorites")?;
            if let Some(index) = array.iter().position(|item| {
                item["source"].as_str() == Some(&record.source)
                    && item["id"].as_str() == Some(&record.id)
            }) {
                array.remove(index);
            } else {
                if array.len() == MAX_LIBRARY_ENTRIES {
                    return Err(StoreError::TooLarge);
                }
                array.push(Value::Object(record.fields()));
                added = true;
            }
            Ok(())
        })?;
        Ok(added)
    }
    fn upsert(
        &self,
        collection: &str,
        record: LibraryRecord,
        most_recent_first: bool,
        limit: Option<usize>,
    ) -> Result<(), StoreError> {
        record.validate()?;
        self.store.update(|document| {
            let array = entries(root(document)?, collection)?;
            let index = array.iter().position(|item| {
                item["source"].as_str() == Some(&record.source)
                    && item["id"].as_str() == Some(&record.id)
            });
            if index.is_none() && array.len() >= MAX_LIBRARY_ENTRIES && limit.is_none() {
                return Err(StoreError::TooLarge);
            }
            let mut fields = match index {
                Some(index) => match array.remove(index) {
                    Value::Object(fields) => fields,
                    _ => return Err(StoreError::InvalidDocument),
                },
                None => Map::new(),
            };
            for (key, value) in record.fields() {
                fields.insert(key, value);
            }
            let value = Value::Object(fields);
            if most_recent_first {
                array.insert(0, value);
            } else {
                array.insert(index.unwrap_or(array.len()), value);
            }
            if let Some(limit) = limit {
                array.truncate(limit);
            }
            Ok(())
        })
    }
    pub fn remove_history(&self, source: &str, id: &str) -> Result<bool, StoreError> {
        self.remove("history", source, id)
    }
    pub fn remove_favorite(&self, source: &str, id: &str) -> Result<bool, StoreError> {
        self.remove("favorites", source, id)
    }
    pub fn clear_history(&self) -> Result<(), StoreError> {
        self.store.update(|document| {
            entries(root(document)?, "history")?.clear();
            Ok(())
        })
    }
    pub fn clear_favorites(&self) -> Result<(), StoreError> {
        self.store.update(|document| {
            entries(root(document)?, "favorites")?.clear();
            Ok(())
        })
    }
    fn remove(&self, collection: &str, source: &str, id: &str) -> Result<bool, StoreError> {
        if !valid_key(source) || !valid_key(id) {
            return Err(StoreError::InvalidName);
        }
        let mut removed = false;
        self.store.update(|document| {
            let array = entries(root(document)?, collection)?;
            if let Some(index) = array.iter().position(|item| {
                item["source"].as_str() == Some(source) && item["id"].as_str() == Some(id)
            }) {
                array.remove(index);
                removed = true;
            }
            Ok(())
        })?;
        Ok(removed)
    }
    pub fn history_page(
        &self,
        start: usize,
        limit: usize,
    ) -> Result<Vec<LibraryRecord>, StoreError> {
        self.page("history", start, limit)
    }
    pub fn favorites_page(
        &self,
        start: usize,
        limit: usize,
    ) -> Result<Vec<LibraryRecord>, StoreError> {
        self.page("favorites", start, limit)
    }
    fn page(
        &self,
        collection: &str,
        start: usize,
        limit: usize,
    ) -> Result<Vec<LibraryRecord>, StoreError> {
        if limit > MAX_LIBRARY_PAGE {
            return Err(StoreError::TooLarge);
        }
        let Some(document) = self.store.read()? else {
            return Ok(Vec::new());
        };
        let Some(value) = document.get(collection) else {
            return Ok(Vec::new());
        };
        let array = value.as_array().ok_or(StoreError::InvalidDocument)?;
        if array.len() > MAX_LIBRARY_ENTRIES {
            return Err(StoreError::TooLarge);
        }
        array
            .iter()
            .skip(start)
            .take(limit)
            .map(LibraryRecord::from_value)
            .collect()
    }
}

fn read_bounded_json(path: &Path) -> Result<Value, StoreError> {
    let mut file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take((MAX_BACKUP_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BACKUP_BYTES {
        return Err(StoreError::TooLarge);
    }
    serde_json::from_slice(&bytes).map_err(StoreError::Json)
}

fn write_bounded_json(path: &Path, value: &Value) -> Result<(), StoreError> {
    let parent = path.parent().ok_or(StoreError::InvalidName)?;
    fs::create_dir_all(parent)?;
    let mut bytes = Vec::new();
    serde_json::to_writer(&mut bytes, value).map_err(StoreError::Json)?;
    if bytes.len() > MAX_BACKUP_BYTES {
        return Err(StoreError::TooLarge);
    }
    let temporary = parent.join(format!(
        ".{}.part-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("backup"),
        std::process::id()
    ));
    {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    if path.exists() {
        fs::remove_file(path)?;
    }
    fs::rename(&temporary, path)?;
    Ok(())
}

fn validate_and_report(state: &Value) -> Result<MigrationReport, StoreError> {
    let object = state.as_object().ok_or(StoreError::InvalidDocument)?;
    if let Some(version) = object.get("schema_version") {
        if version.as_u64() != Some(1) {
            return Err(StoreError::InvalidDocument);
        }
    }
    let mut report = MigrationReport::default();
    for name in ["history", "favorites"] {
        if let Some(items) = object.get(name) {
            let items = items.as_array().ok_or(StoreError::InvalidDocument)?;
            if items.len() > MAX_LIBRARY_ENTRIES {
                return Err(StoreError::TooLarge);
            }
            for item in items {
                LibraryRecord::from_value(item)?;
            }
            if name == "history" {
                report.history_imported = items.len();
            } else {
                report.favorites_imported = items.len();
            }
        }
    }
    if let Some(settings) = object.get("settings") {
        report.settings_imported = settings
            .as_object()
            .ok_or(StoreError::InvalidDocument)?
            .len();
    }
    report.active_source_imported = object.get("active_source").is_some();
    Ok(report)
}

fn collect_legacy(
    value: &Value,
    history: &mut Vec<Result<LibraryRecord, StoreError>>,
    favorites: &mut Vec<Result<LibraryRecord, StoreError>>,
    settings: &mut Vec<(String, Value)>,
    active_source: &mut Option<String>,
    report: &mut MigrationReport,
) {
    let Some(object) = value.as_object() else {
        return;
    };
    if let Some(source) = object
        .get("active_source")
        .or_else(|| object.get("activeSource"))
        .or_else(|| object.get("current_source"))
        .or_else(|| object.get("currentSource"))
        .or_else(|| object.get("source"))
        .and_then(Value::as_str)
    {
        *active_source = Some(source.to_string());
    }
    if let Some(values) = object.get("settings").and_then(Value::as_object) {
        settings.extend(
            values
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
    }
    // Hawk exports are frequently a flat object. Preserve the known TVBox
    // preference keys and leave crawler payloads untouched.
    const FLAT_SETTINGS: &[(&str, &str)] = &[
        ("API_URL", "api_url"),
        ("LIVE_API_URL", "live_api_url"),
        ("HOME_API", "home_api"),
        ("DEFAULT_PARSE", "default_parse"),
        ("PARSE_DEFAULT", "default_parse"),
        ("parse_default", "default_parse"),
        ("DEBUG_OPEN", "debug"),
        ("PLAY_TYPE", "play_type"),
        ("PLAY_RENDER", "play_render"),
        ("PLAY_SCALE", "play_scale"),
        ("PLAYER_AUDIO_PASSTHROUGH", "audio_passthrough"),
        ("HISTORY_NUM", "history_num"),
        ("DEFAULT_LOAD_LIVE", "DEFAULT_LOAD_LIVE"),
        ("SHOW_PREVIEW", "show_preview"),
        ("DOH_URL", "doh_url"),
        ("DOH_JSON", "doh_json"),
        ("EPG_URL", "epg_url"),
        ("EPG_HISTORY", "epg_history"),
        ("LIVE_PLAY_TYPE", "live_play_type"),
        ("LIVE_GROUP_INDEX", "live_group_index"),
        ("LIVE_CHANNEL_REVERSE", "live_channel_reverse"),
        ("LIVE_CROSS_GROUP", "live_cross_group"),
        ("LIVE_CONNECT_TIMEOUT", "live_connect_timeout"),
        ("LIVE_SHOW_NET_SPEED", "live_show_net_speed"),
        ("LIVE_SHOW_TIME", "live_show_time"),
        ("M3U8_PURE", "m3u8_pure"),
        ("M3U8_PURIFY", "m3u8_pure"),
        ("m3u8_purify", "m3u8_pure"),
        ("SEARCH_VIEW", "search_view"),
        ("SOURCES_FOR_SEARCH", "search_sources"),
        ("checked_sources_for_search", "search_sources"),
        ("FAST_SEARCH", "fast_search"),
        ("FAST_SEARCH_MODE", "fast_search"),
        ("fast_search_mode", "fast_search"),
        ("MULTI_LINE", "multi_line"),
        ("SUBTITLE_TEXT_SIZE", "subtitle_text_size"),
        ("SUBTITLE_TIME_DELAY", "subtitle_time_delay"),
        ("REMOTE_TVBOX", "remote_tvbox_host"),
        ("PLAYER_IS_LIVE", "player_is_live"),
        ("LIVE_WEB_HEADER", "live_web_header"),
        ("WALLPAPER", "wallpaper"),
        ("DEBUG", "debug"),
        // Older Hawk exports preserve the Java preference names in lower
        // case, while some backup tools use the subscription aliases below.
        ("api_url", "api_url"),
        ("live_api_url", "live_api_url"),
        ("home_api", "home_api"),
        ("default_parse", "default_parse"),
        ("scheme", "scheme"),
        ("local", "local"),
        ("clan", "clan"),
        ("API_SCHEME", "scheme"),
        ("API_LOCAL", "local"),
        ("API_CLAN", "clan"),
    ];
    for (legacy, current) in FLAT_SETTINGS {
        if let Some(value) = object.get(*legacy) {
            settings.push(((*current).to_owned(), value.clone()));
        }
    }
    for key in ["history", "vodRecord", "records"] {
        if let Some(values) = object.get(key).and_then(Value::as_array) {
            history.extend(values.iter().map(parse_legacy_record));
        }
    }
    for key in ["favorites", "collect", "vodCollect"] {
        if let Some(values) = object.get(key).and_then(Value::as_array) {
            favorites.extend(values.iter().map(parse_legacy_record));
        }
    }
    // A few backup exporters wrap the actual preference document in a
    // `data`, `config` or `state` object. Walk those wrappers so settings and
    // records are imported without requiring a format-specific branch.
    for key in ["data", "config", "state", "store"] {
        if let Some(nested) = object.get(key) {
            collect_legacy(nested, history, favorites, settings, active_source, report);
        }
    }
    if object.get("schema_version").is_none()
        && object.get("history").is_none()
        && object.get("favorites").is_none()
    {
        report.skipped_records += 1;
    }
}

fn parse_legacy_record(value: &Value) -> Result<LibraryRecord, StoreError> {
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| value.get(*key).and_then(Value::as_str))
            .unwrap_or("")
            .to_string()
    };
    // Room/Hawk exports are not consistent about JSON types.  Room usually
    // emits numbers while Hawk adapters and hand written backups commonly
    // stringify them.  Accept both representations so a legacy export does
    // not silently lose resume position, episode index or timestamps.
    let number = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| {
                let value = value.get(*key)?;
                value.as_u64().or_else(|| {
                    value
                        .as_str()
                        .and_then(|text| text.trim().parse::<u64>().ok())
                })
            })
            .unwrap_or(0)
    };
    let optional_text = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| value.get(*key).and_then(Value::as_str))
            .unwrap_or("")
            .to_string()
    };
    let record = LibraryRecord {
        source: text(&["source", "key", "sourceKey"]),
        id: text(&["id", "vod_id", "vodId"]),
        title: text(&["title", "name", "vod_name"]),
        poster: text(&["poster", "pic", "vod_pic"]),
        position_ms: number(&["position_ms"]),
        play_index: number(&["play_index", "playIndex"]),
        duration_ms: number(&["duration_ms", "duration"]),
        updated_at_ms: number(&["updated_at_ms", "updateTime", "updatedAt"]),
        play_flag: optional_text(&["play_flag", "playFlag"]),
        play_note: optional_text(&["play_note", "playNote"]),
        player_cfg: optional_text(&["player_cfg", "playerCfg"]),
        reverse_sort: value
            .get("reverse_sort")
            .or_else(|| value.get("reverseSort"))
            .and_then(|value| {
                value.as_bool().or_else(|| {
                    value.as_str().and_then(|text| match text.trim() {
                        "1" | "true" | "TRUE" | "yes" | "on" => Some(true),
                        "0" | "false" | "FALSE" | "no" | "off" => Some(false),
                        _ => None,
                    })
                })
            })
            .unwrap_or(false),
    };
    record.validate().map(|_| record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    fn directory() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "tvbox-library-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn ensure_defaults_normalizes_numeric_boolean_exports() {
        let directory = directory();
        let state = UserStateStore::open(&directory).unwrap();
        state.set_setting("home_rec_style", Value::from(1)).unwrap();
        state.set_setting("parse_webview", Value::from(0)).unwrap();
        state.ensure_defaults().unwrap();
        assert_eq!(
            state.setting("home_rec_style").unwrap(),
            Some(Value::Bool(true))
        );
        assert_eq!(
            state.setting("parse_webview").unwrap(),
            Some(Value::Bool(false))
        );
    }
    fn record(source: &str, id: &str, position: u64) -> LibraryRecord {
        LibraryRecord {
            source: source.into(),
            id: id.into(),
            title: "fixture".into(),
            poster: "".into(),
            position_ms: position,
            play_index: 0,
            duration_ms: 90_000,
            updated_at_ms: 123,
            play_flag: String::new(),
            play_note: String::new(),
            player_cfg: String::new(),
            reverse_sort: false,
        }
    }
    #[test]
    fn legacy_playback_metadata_is_preserved_without_treating_flag_as_duration() {
        let directory = directory();
        let state = UserStateStore::open(&directory).unwrap();
        let path = directory.join("legacy.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "history": [{
                    "key": "source",
                    "vod_id": "item",
                    "name": "Title",
                    "pic": "poster",
                    "playIndex": 1234,
                    "playFlag": "线路二",
                    "playNote": "备注",
                    "playerCfg": "{\"pl\":0}",
                    "reverseSort": true
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        state.import_legacy_json(&path).unwrap();
        let value = state.history("source", "item").unwrap().unwrap();
        assert_eq!(value.position_ms, 0);
        assert_eq!(value.play_index, 1234);
        assert_eq!(value.duration_ms, 0);
        assert_eq!(value.play_flag, "线路二");
        assert_eq!(value.play_note, "备注");
        assert_eq!(value.player_cfg, "{\"pl\":0}");
        assert!(value.reverse_sort);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_string_numbers_and_boolean_flags_are_converted() {
        let directory = directory();
        let state = UserStateStore::open(&directory).unwrap();
        let path = directory.join("legacy-string-types.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "history": [{
                    "sourceKey": "source",
                    "vodId": "item",
                    "name": "Title",
                    "pic": "poster",
                    "position_ms": "1200",
                    "playIndex": "7",
                    "duration": "9000",
                    "updateTime": "42",
                    "reverseSort": "1"
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        state.import_legacy_json(&path).unwrap();
        let value = state.history("source", "item").unwrap().unwrap();
        assert_eq!(value.position_ms, 1200);
        assert_eq!(value.play_index, 7);
        assert_eq!(value.duration_ms, 9000);
        assert_eq!(value.updated_at_ms, 42);
        assert!(value.reverse_sort);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn wrapped_backup_imports_subscription_aliases_and_active_source() {
        let directory = directory();
        let state = UserStateStore::open(&directory).unwrap();
        let path = directory.join("wrapped.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "data": {
                    "activeSource": "source-a",
                    "API_SCHEME": "https",
                    "API_LOCAL": "local-token",
                    "API_CLAN": "clan-token",
                    "history": []
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let report = state.import_legacy_json(&path).unwrap();
        assert!(report.active_source_imported);
        assert_eq!(state.active_source().unwrap().as_deref(), Some("source-a"));
        assert_eq!(state.setting("scheme").unwrap(), Some(Value::from("https")));
        assert_eq!(
            state.setting("local").unwrap(),
            Some(Value::from("local-token"))
        );
        assert_eq!(
            state.setting("clan").unwrap(),
            Some(Value::from("clan-token"))
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn favorite_lookup_and_toggle_work_beyond_the_first_page() {
        let directory = directory();
        let state = UserStateStore::open(&directory).unwrap();
        for index in 0..105 {
            state
                .add_favorite(record("one", &index.to_string(), 0))
                .unwrap();
        }
        assert!(state.favorite("one", "104").unwrap().is_some());
        assert!(!state.toggle_favorite(record("one", "104", 0)).unwrap());
        assert!(state.favorite("one", "104").unwrap().is_none());
        assert!(state.toggle_favorite(record("two", "104", 0)).unwrap());
        assert!(state.favorite("two", "104").unwrap().is_some());
        assert!(state.favorite("one", "104").unwrap().is_none());
        assert!(state.favorites_page(0, 4096).is_err()); // do not misuse the page limit
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn history_favorites_and_settings_round_trip_without_cross_source_collisions() {
        let directory = directory();
        let state = UserStateStore::open(&directory).unwrap();
        state.record_history(record("one", "42", 100)).unwrap();
        state.record_history(record("two", "42", 200)).unwrap();
        state.record_history(record("one", "42", 300)).unwrap();
        let history = state.history_page(0, 100).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].source, "one");
        assert_eq!(history[0].position_ms, 300);
        state.add_favorite(record("one", "42", 0)).unwrap();
        state.add_favorite(record("one", "42", 0)).unwrap();
        assert_eq!(state.favorites_page(0, 100).unwrap().len(), 1);
        assert!(state.remove_favorite("one", "42").unwrap());
        assert!(!state.remove_favorite("one", "42").unwrap());
        state
            .set_setting("audio", serde_json::json!({"downmix":true,"offset":-250}))
            .unwrap();
        state.activate_source("two").unwrap();
        let reopened = UserStateStore::open(&directory).unwrap();
        assert_eq!(reopened.active_source().unwrap(), Some("two".into()));
        assert_eq!(reopened.setting("audio").unwrap().unwrap()["offset"], -250);
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn bounded_history_updates_and_retention_settings_are_atomic() {
        let directory = directory();
        let state = UserStateStore::open(&directory).unwrap();
        for index in 0..110 {
            state
                .record_history_with_limit(record("source", &index.to_string(), index), 100)
                .unwrap();
        }
        assert_eq!(state.history_page(0, 100).unwrap().len(), 100);
        state
            .record_history_with_limit(record("source", "50", 999), 100)
            .unwrap();
        let history = state.history_page(0, 100).unwrap();
        assert_eq!(history[0].id, "50");
        assert_eq!(history[0].position_ms, 999);
        assert_eq!(history.iter().filter(|entry| entry.id == "50").count(), 1);
        state.add_favorite(record("source", "favorite", 0)).unwrap();
        state.set_history_retention(1).unwrap();
        assert_eq!(state.history_page(0, 100).unwrap().len(), 50);
        state.set_history_retention(0).unwrap();
        let reopened = UserStateStore::open(&directory).unwrap();
        assert_eq!(
            reopened.setting("history_num").unwrap(),
            Some(Value::from(0))
        );
        assert_eq!(reopened.history_page(0, 100).unwrap().len(), 30);
        assert_eq!(reopened.history_page(0, 100).unwrap()[0].id, "50");
        assert!(reopened.favorite("source", "favorite").unwrap().is_some());
        assert!(reopened.set_history_retention(3).is_err());
        assert!(reopened
            .record_history_with_limit(record("source", "bad", 0), 0)
            .is_err());
        assert!(reopened.history("source", "bad").unwrap().is_none());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn full_legacy_sized_history_accepts_new_record_before_retention() {
        let directory = directory();
        let state = UserStateStore::open(&directory).unwrap();
        let history = (0..MAX_LIBRARY_ENTRIES)
            .map(|index| Value::Object(record("source", &index.to_string(), 0).fields()))
            .collect::<Vec<_>>();
        state
            .store
            .write(&serde_json::json!({"schema_version": 1, "history": history}))
            .unwrap();
        state
            .record_history_with_limit(record("source", "newest", 0), 30)
            .unwrap();
        let history = state.history_page(0, 100).unwrap();
        assert_eq!(history.len(), 30);
        assert_eq!(history[0].id, "newest");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn history_retention_keeps_newest_records() {
        let directory = directory();
        let state = UserStateStore::open(&directory).unwrap();
        for index in 0..4 {
            state
                .record_history(record("source", &index.to_string(), index))
                .unwrap();
        }
        state.trim_history(2).unwrap();
        let history = state.history_page(0, 100).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].id, "3");
        assert_eq!(history[1].id, "2");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn backup_round_trip_and_legacy_field_mapping() {
        let directory = directory();
        let state = UserStateStore::open(&directory).unwrap();
        state.record_history(record("source", "old", 123)).unwrap();
        let backup = directory.join("backup.json");
        state.export_backup(&backup).unwrap();
        let restored_dir = directory.join("restored");
        let restored = UserStateStore::open(&restored_dir).unwrap();
        let report = restored.restore_backup(&backup).unwrap();
        assert_eq!(report.history_imported, 1);
        assert_eq!(
            restored
                .history("source", "old")
                .unwrap()
                .unwrap()
                .position_ms,
            123
        );

        let legacy = directory.join("legacy.json");
        std::fs::write(
            &legacy,
            serde_json::json!({
                "currentSource": "legacy-source",
                "history": [{"key":"legacy-source", "vod_id":"v1", "name":"Title", "pic":"poster", "playIndex": 77}],
                "collect": [{"source":"legacy-source", "id":"v2", "title":"Saved", "poster":""}],
                "settings": {"history_num": 2}
            })
            .to_string(),
        )
        .unwrap();
        let report = restored.import_legacy_json(&legacy).unwrap();
        assert_eq!(report.history_imported, 1);
        assert_eq!(report.favorites_imported, 1);
        assert_eq!(
            restored.active_source().unwrap().as_deref(),
            Some("legacy-source")
        );
        assert_eq!(
            restored
                .history("legacy-source", "v1")
                .unwrap()
                .unwrap()
                .play_index,
            77
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_directory_imports_flat_hawk_export_once() {
        let directory = directory();
        std::fs::write(
            directory.join("tvbox.json"),
            serde_json::json!({
                "API_URL": "https://example.test/api",
                "LIVE_API_URL": "https://example.test/live",
                "HISTORY_NUM": 2,
                "history": []
            })
            .to_string(),
        )
        .unwrap();
        let state = UserStateStore::open(&directory).unwrap();
        let report = state.import_legacy_directory(&directory).unwrap();
        assert_eq!(report.settings_imported, 3);
        assert_eq!(
            state.setting("api_url").unwrap(),
            Some(Value::String("https://example.test/api".into()))
        );
        assert_eq!(state.setting("history_num").unwrap(), Some(Value::from(2)));
        assert_eq!(
            state.import_legacy_directory(&directory).unwrap(),
            MigrationReport::default()
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
}
