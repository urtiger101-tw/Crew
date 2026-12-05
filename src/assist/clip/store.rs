//! On-disk clip index: `index.json` plus `files/` for copies, guarded by a lock file.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LOCK_WAIT: Duration = Duration::from_secs(3);
/// Holders keep the lock for milliseconds; older locks were left by a crashed process.
const LOCK_STALE: Duration = Duration::from_secs(10);
const LOCK_RETRY: Duration = Duration::from_millis(20);

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Image,
    File,
    Text,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::File => "file",
            Kind::Text => "text",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "image" => Some(Kind::Image),
            "file" => Some(Kind::File),
            "text" => Some(Kind::Text),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub created_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The file lives under the store and is deleted together with the entry.
    #[serde(default)]
    pub owned: bool,
}

#[derive(Serialize, Deserialize, Debug, Default)]
pub struct Index {
    pub next: u64,
    pub entries: Vec<Entry>,
}

impl Index {
    pub fn allocate_id(&mut self) -> String {
        self.next = self.next.max(1);
        let id = format!("c{}", self.next);
        self.next += 1;
        id
    }

    /// Like `find`, but `last` means the newest entry that has a path (image or file).
    pub fn find_path(&self, id: &str) -> Option<&Entry> {
        if id == "last" {
            return self.entries.iter().rev().find(|e| e.path.is_some());
        }
        self.find(id)
    }

    /// `last`, `cN` or a bare `N`.
    pub fn find(&self, id: &str) -> Option<&Entry> {
        if id == "last" {
            return self.entries.last();
        }
        let wanted = normalize_id(id)?;
        self.entries.iter().find(|e| e.id == wanted)
    }
}

pub fn normalize_id(id: &str) -> Option<String> {
    let digits = id.strip_prefix('c').unwrap_or(id);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("c{}", digits.trim_start_matches('0')))
        .filter(|v| v != "c")
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

/// `$CREW_CLIP_HOME` (absolute or relative to the current directory) or the user data dir.
pub fn home() -> Result<PathBuf> {
    if let Some(value) = crate::brand::env_os("CLIP_HOME") {
        anyhow::ensure!(!value.is_empty(), "CREW_CLIP_HOME must not be empty");
        return Ok(std::path::absolute(PathBuf::from(value))?);
    }
    Ok(dirs::data_local_dir()
        .context("could not locate the user data directory; set CREW_CLIP_HOME")?
        .join("crew")
        .join("clips"))
}

pub fn files_dir(home: &Path) -> PathBuf {
    home.join("files")
}

pub fn load(home: &Path) -> Result<Index> {
    let path = home.join("index.json");
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .with_context(|| format!("clip index is damaged: {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Index::default()),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn save(home: &Path, index: &Index) -> Result<()> {
    let path = home.join("index.json");
    let tmp = home.join(format!("index.json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(index)?)
        .with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::Error::new(e).context(format!("cannot replace {}", path.display()))
    })
}

struct LockGuard(PathBuf);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn is_stale(lock: &Path) -> bool {
    std::fs::metadata(lock)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age > LOCK_STALE)
}

fn acquire(home: &Path) -> Result<LockGuard> {
    let lock = home.join("index.lock");
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
        {
            Ok(_) => return Ok(LockGuard(lock)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if is_stale(&lock) {
                    // Rename first: only one waiter can win the stale lock, so a second
                    // waiter never deletes the lock the first one just created.
                    let taken = home.join(format!("index.lock.stale-{}", std::process::id()));
                    if std::fs::rename(&lock, &taken).is_ok() {
                        let _ = std::fs::remove_file(&taken);
                    }
                    continue;
                }
                if Instant::now() >= deadline {
                    bail!(
                        "clip store is busy; remove {} if no crew clip is running",
                        lock.display()
                    );
                }
                std::thread::sleep(LOCK_RETRY);
            }
            Err(e) => return Err(e).with_context(|| format!("cannot lock {}", lock.display())),
        }
    }
}

/// Runs `change` on the locked index and saves it only when `change` succeeds.
pub fn update<T>(home: &Path, change: impl FnOnce(&mut Index) -> Result<T>) -> Result<T> {
    std::fs::create_dir_all(home).with_context(|| format!("cannot create {}", home.display()))?;
    let _guard = acquire(home)?;
    let mut index = load(home)?;
    let out = change(&mut index)?;
    save(home, &index)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crew-clip-store-{label}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ids_are_monotonic_and_resolve_by_alias() {
        let mut index = Index::default();
        for _ in 0..3 {
            let id = index.allocate_id();
            index.entries.push(Entry {
                id,
                kind: Kind::Text,
                label: None,
                created_at_unix_ms: 0,
                path: None,
                text: Some("x".into()),
                owned: false,
            });
        }
        assert_eq!(index.entries[2].id, "c3");
        assert_eq!(index.find("last").unwrap().id, "c3");
        assert_eq!(index.find("2").unwrap().id, "c2");
        assert_eq!(index.find("c01").unwrap().id, "c1");
        assert!(index.find("c9").is_none());
        assert!(index.find("x1").is_none());
        assert_eq!(normalize_id("c0"), None);
    }

    #[test]
    fn update_saves_only_on_success_and_releases_lock() {
        let home = temp_home("update");
        update(&home, |i| {
            i.allocate_id();
            Ok(())
        })
        .unwrap();
        let failed: Result<()> = update(&home, |i| {
            i.allocate_id();
            bail!("no")
        });
        assert!(failed.is_err());
        assert_eq!(load(&home).unwrap().next, 2);
        assert!(!home.join("index.lock").exists());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_crashed_holders_lock_is_taken_over_once_stale() {
        let home = temp_home("stale");
        let lock = std::fs::File::create(home.join("index.lock")).unwrap();
        lock.set_modified(SystemTime::now() - LOCK_STALE - Duration::from_secs(1))
            .unwrap();
        drop(lock);
        let started = Instant::now();
        update(&home, |i| {
            i.allocate_id();
            Ok(())
        })
        .unwrap();
        assert!(
            started.elapsed() < LOCK_WAIT,
            "stale lock was not taken over"
        );
        assert!(!home.join("index.lock").exists());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn damaged_index_is_reported_not_replaced() {
        let home = temp_home("damaged");
        std::fs::write(home.join("index.json"), "{not json").unwrap();
        assert!(load(&home).unwrap_err().to_string().contains("damaged"));
        std::fs::remove_dir_all(home).unwrap();
    }
}
