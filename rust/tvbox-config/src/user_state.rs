//! Rust settings, history and favorites persistence on top of the atomic store.
//! Operations are blocking host work and belong on the application's CPU/I/O
//! worker, not its render thread. Legacy Room/Hawk import is a separate migration.

use crate::store::{JsonStore, StoreError};
use serde_json::{Map, Value};
use std::path::Path;

pub const MAX_LIBRARY_ENTRIES: usize = 4096;
pub const MAX_LIBRARY_PAGE: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryRecord {
    pub source: String,
    pub id: String,
    pub title: String,
    pub poster: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub updated_at_ms: u64,
}
impl LibraryRecord {
    fn validate(&self) -> Result<(), StoreError> {
        if !valid_key(&self.source) || !valid_key(&self.id) {
            return Err(StoreError::InvalidName);
        }
        if self.title.len() > 4096 || self.poster.len() > 8192 {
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
            ("duration_ms", Value::from(self.duration_ms)),
            ("updated_at_ms", Value::from(self.updated_at_ms)),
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
        let record = Self {
            source: string("source")?,
            id: string("id")?,
            title: string("title")?,
            poster: string("poster")?,
            position_ms: integer("position_ms")?,
            duration_ms: integer("duration_ms")?,
            updated_at_ms: integer("updated_at_ms")?,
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
    fn record(source: &str, id: &str, position: u64) -> LibraryRecord {
        LibraryRecord {
            source: source.into(),
            id: id.into(),
            title: "fixture".into(),
            poster: "".into(),
            position_ms: position,
            duration_ms: 90_000,
            updated_at_ms: 123,
        }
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
}
