//! Bounded atomic JSON persistence for Rust settings/subscription/user state.
//! Cloned stores serialize updates; writes publish by same-directory rename and
//! never replace the last good document after a parse, size or pre-publication
//! write failure. Directory-sync errors after publication are reported separately.
//! This does not itself migrate legacy Room/Hawk databases.

use serde_json::Value;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT_PART: AtomicU64 = AtomicU64::new(0);
pub const MAX_STORE_BYTES: usize = crate::MAX_DOCUMENT + crate::MAX_BASE + 4096;

#[derive(Debug)]
pub enum StoreError {
    InvalidName,
    InvalidLimit,
    InvalidDocument,
    UnsafeTarget,
    TooLarge,
    Json(serde_json::Error),
    Io(io::Error),
    PublishedButUnsynced(io::Error),
}
impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName => f.write_str("invalid store filename"),
            Self::InvalidLimit => f.write_str("invalid store size limit"),
            Self::InvalidDocument => f.write_str("invalid store document schema"),
            Self::UnsafeTarget => f.write_str("store target is not a regular owned file/directory"),
            Self::TooLarge => f.write_str("store document exceeds its byte limit"),
            Self::Json(error) => write!(f, "invalid store JSON: {error}"),
            Self::Io(error) => write!(f, "store I/O failed: {error}"),
            Self::PublishedButUnsynced(error) => {
                write!(f, "store published but directory sync failed: {error}")
            }
        }
    }
}
impl std::error::Error for StoreError {}
impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone)]
pub struct JsonStore {
    path: PathBuf,
    max_bytes: usize,
    gate: Arc<Mutex<()>>,
}
impl JsonStore {
    pub fn open(root: impl AsRef<Path>, name: &str, max_bytes: usize) -> Result<Self, StoreError> {
        let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9'));
        if name.is_empty()
            || name.len() > 128
            || name.starts_with('.')
            || name.ends_with('.')
            || reserved
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(StoreError::InvalidName);
        }
        if max_bytes == 0 || max_bytes > MAX_STORE_BYTES {
            return Err(StoreError::InvalidLimit);
        }
        fs::create_dir_all(root.as_ref())?;
        let info = fs::symlink_metadata(root.as_ref())?;
        if info.file_type().is_symlink() || !info.is_dir() {
            return Err(StoreError::UnsafeTarget);
        }
        let path = root.as_ref().join(name);
        validate_target(&path)?;
        Ok(Self {
            path,
            max_bytes,
            gate: Arc::new(Mutex::new(())),
        })
    }
    pub fn read(&self) -> Result<Option<Value>, StoreError> {
        let _guard = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        self.read_locked()
    }
    pub fn write(&self, document: &Value) -> Result<(), StoreError> {
        let _guard = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        self.write_locked(document)
    }
    /// Atomic read-modify-write within this store and its clones. Failure in the
    /// closure leaves the persisted document unchanged.
    pub fn update<F>(&self, update: F) -> Result<(), StoreError>
    where
        F: FnOnce(&mut Value) -> Result<(), StoreError>,
    {
        let _guard = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        let mut document = self
            .read_locked()?
            .unwrap_or_else(|| Value::Object(Default::default()));
        update(&mut document)?;
        self.write_locked(&document)
    }
    fn read_locked(&self) -> Result<Option<Value>, StoreError> {
        validate_target(&self.path)?;
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(StoreError::Io(error)),
        };
        let mut bytes = Vec::new();
        file.take(self.max_bytes as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > self.max_bytes {
            return Err(StoreError::TooLarge);
        }
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(StoreError::Json)
    }
    fn write_locked(&self, document: &Value) -> Result<(), StoreError> {
        let mut writer = BoundedWriter {
            bytes: Vec::new(),
            limit: self.max_bytes,
            exceeded: false,
        };
        if let Err(error) = serde_json::to_writer(&mut writer, document) {
            return Err(if writer.exceeded {
                StoreError::TooLarge
            } else {
                StoreError::Json(error)
            });
        }
        validate_target(&self.path)?;
        let root = self.path.parent().ok_or(StoreError::InvalidName)?;
        let filename = self
            .path
            .file_name()
            .ok_or(StoreError::InvalidName)?
            .to_string_lossy();
        let mut part = None;
        for _ in 0..32 {
            let id = NEXT_PART.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!(".{filename}.{}.{}.part", std::process::id(), id));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    part = Some((PartFile(path), file));
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(StoreError::Io(error)),
            }
        }
        let (part, mut file) = part.ok_or_else(|| {
            StoreError::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "temporary file collisions",
            ))
        })?;
        file.write_all(&writer.bytes)?;
        file.sync_all()?;
        drop(file); // Windows requires the part file handle closed before rename.
        validate_target(&self.path)?;
        fs::rename(&part.0, &self.path)?;
        // Android/Linux: sync the directory entry as well as file data.
        #[cfg(unix)]
        File::open(root)
            .and_then(|dir| dir.sync_all())
            .map_err(StoreError::PublishedButUnsynced)?;
        Ok(())
    }
}
fn validate_target(path: &Path) -> Result<(), StoreError> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() && !info.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(StoreError::UnsafeTarget),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StoreError::Io(error)),
    }
}
struct PartFile(PathBuf);
impl Drop for PartFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
struct BoundedWriter {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}
impl Write for BoundedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "JSON store size limit",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn directory() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "tvbox-store-{}-{}",
            std::process::id(),
            NEXT_PART.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }
    #[test]
    fn atomic_json_preserves_previous_document_on_failed_update() {
        let root = directory();
        let store = JsonStore::open(&root, "config.json", 256).unwrap();
        let old = serde_json::json!({"ext":{"headers":{"token":"fixture"}}});
        store.write(&old).unwrap();
        assert_eq!(store.read().unwrap(), Some(old.clone()));
        assert!(matches!(
            store.write(&Value::String("x".repeat(300))),
            Err(StoreError::TooLarge)
        ));
        assert!(matches!(
            store.update(|value| {
                *value = Value::Null;
                Err(StoreError::UnsafeTarget)
            }),
            Err(StoreError::UnsafeTarget)
        ));
        assert_eq!(store.read().unwrap(), Some(old));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn cloned_stores_serialize_read_modify_write() {
        let root = directory();
        let store = JsonStore::open(&root, "state.json", 1024).unwrap();
        store.write(&serde_json::json!({"count":0})).unwrap();
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let store = store.clone();
                std::thread::spawn(move || {
                    for _ in 0..10 {
                        store
                            .update(|value| {
                                let n = value["count"].as_u64().unwrap();
                                value["count"] = Value::from(n + 1);
                                Ok(())
                            })
                            .unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(store.read().unwrap().unwrap()["count"], 40);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn refuses_traversal_and_nonfile_targets() {
        let root = directory();
        assert!(matches!(
            JsonStore::open(&root, "../escape", 256),
            Err(StoreError::InvalidName)
        ));
        fs::create_dir(root.join("directory.json")).unwrap();
        assert!(matches!(
            JsonStore::open(&root, "directory.json", 256),
            Err(StoreError::UnsafeTarget)
        ));
        fs::remove_dir_all(root).unwrap();
    }
}
