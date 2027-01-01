//! platform/state/node/stateService.ts: `FileStorage`, the `storage.json` of the user data folder that main
//! process services keep their state in (profiles and their associations, the telemetry machine id).
//! Saves are written at once, as `SaveStrategy.IMMEDIATE`; upstream's delayed strategy only batches them.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

pub struct FileStorage {
    path: PathBuf,
    storage: Map<String, Value>,
    last_saved_contents: String,
    initialized: bool,
    closed: bool,
}

impl FileStorage {
    pub fn new(path: &Path) -> FileStorage {
        FileStorage { path: path.to_owned(), storage: Map::new(), last_saved_contents: String::new(), initialized: false, closed: false }
    }

    /// `new` then `init`: the state service as main.ts creates it.
    pub fn open(path: &Path) -> FileStorage {
        let mut storage = FileStorage::new(path);
        storage.init();
        storage
    }

    /// Reads the file. A missing or unreadable file keeps the items set so far; one that is not a JSON object too,
    /// as `JSON.parse` throwing leaves `this.storage` alone.
    pub fn init(&mut self) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        match fs::read_to_string(&self.path) {
            Ok(contents) => {
                if let Ok(Value::Object(storage)) = serde_json::from_str(&contents) {
                    self.storage = storage;
                }
                self.last_saved_contents = contents;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => eprintln!("[state] reading {}: {error}", self.path.display()),
        }
    }

    /// `getItem`: `None` for a missing or null item.
    pub fn get_item(&self, key: &str) -> Option<&Value> {
        self.storage.get(key).filter(|value| !value.is_null())
    }

    pub fn set_item(&mut self, key: &str, data: Option<Value>) {
        self.set_items(vec![(key.to_owned(), data)]);
    }

    /// `setItems`: `None` or null removes an item.
    pub fn set_items(&mut self, items: Vec<(String, Option<Value>)>) {
        let mut save = false;
        for (key, data) in items {
            match data.filter(|data| !data.is_null()) {
                None => save |= self.storage.shift_remove(&key).is_some(),
                Some(data) if self.storage.get(&key) == Some(&data) => {}
                Some(data) => {
                    self.storage.insert(key, data);
                    save = true;
                }
            }
        }
        if save {
            self.save();
        }
    }

    pub fn remove_item(&mut self, key: &str) {
        if self.storage.shift_remove(key).is_some() {
            self.save();
        }
    }

    /// `close`: later changes stay in memory only.
    pub fn close(&mut self) {
        self.save();
        self.closed = true;
    }

    fn save(&mut self) {
        if self.closed || !self.initialized {
            return;
        }
        let serialized = to_json_4(&self.storage);
        if serialized == self.last_saved_contents {
            return;
        }
        match save_atomic(&self.path, serialized.as_bytes()) {
            Ok(()) => self.last_saved_contents = serialized,
            Err(error) => eprintln!("[state] writing {}: {error}", self.path.display()),
        }
    }
}

/// `writeFile` with `atomic: { postfix: '.vsctmp' }`. Each save owns its staging file, so retry
/// and cleanup cannot publish or remove another window's pending write.
fn save_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::Builder::new().suffix(".vsctmp").tempfile_in(parent)?;
    file.write_all(contents)?;
    let mut temporary = file.into_temp_path();
    let mut retries = 0;
    loop {
        match temporary.persist(path) {
            Ok(()) => return Ok(()),
            Err(error) if retry_rename(&error.error, retries, cfg!(windows)) => {
                temporary = error.path;
                retries += 1;
                // IMMEDIATE saves can run on the UI thread. Give a competing writer a turn without
                // introducing timed sleeps or queueing an older state behind a newer save.
                std::thread::yield_now();
            }
            Err(error) => return Err(error.error),
        }
    }
}

/// ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION.
fn retry_rename(error: &io::Error, retries: u8, windows: bool) -> bool {
    windows && retries < 5 && matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

/// `JSON.stringify(value, null, 4)`.
fn to_json_4(value: &Map<String, Value>) -> String {
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    serde::Serialize::serialize(value, &mut serializer).expect("a JSON map serializes");
    String::from_utf8(out).expect("serde_json writes UTF-8")
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod save_tests {
    use super::*;

    #[test]
    fn failed_save_cleans_up_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("storage.json");
        fs::create_dir_all(&target).unwrap();
        let mut storage = FileStorage::open(&target);
        storage.set_item("k", Some(serde_json::json!("v")));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        fs::remove_dir(&target).unwrap();
        storage.close();
        assert_eq!(FileStorage::open(&target).get_item("k"), Some(&serde_json::json!("v")));
    }

    #[test]
    fn only_transient_windows_locks_retry_with_a_bound() {
        for code in [5, 32, 33] {
            let error = io::Error::from_raw_os_error(code);
            assert!(retry_rename(&error, 4, true));
            assert!(!retry_rename(&error, 5, true));
            assert!(!retry_rename(&error, 0, false));
        }
        assert!(!retry_rename(&io::Error::from_raw_os_error(2), 0, true));
    }
}
