// Jellyfin owns (and deletes) each playback prefix. Keep independent hard links
// to immutable segments, never the session's playlist or its source media.
use crate::job::Job;
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Cache {
    root: PathBuf,
    id: String,
    pub limit: u64,
    ttl: Duration,
}

struct Entry {
    matches: bool,
    path: PathBuf,
    first: i32,
    end: i32,
    size: u64,
    age: Duration,
}

impl Cache {
    pub fn prune(directory: &str, size_gib: u32, minutes: u32) -> Result<()> {
        let cache = Self {
            root: Path::new(directory).join(".jrt-cache"),
            id: String::new(),
            limit: u64::from(size_gib) << 30,
            ttl: Duration::from_secs(u64::from(minutes) * 60),
        };
        if cache.root.is_dir() {
            let _lock = cache.lock()?;
            cache.entries(cache.limit)?;
        }
        Ok(())
    }

    pub fn new(
        prefix: &str,
        addr: &str,
        key: &[u8; 32],
        job: &Job,
        segment_ms: u64,
        size_gib: u32,
        minutes: u32,
    ) -> Result<Self> {
        let root = Path::new(prefix)
            .parent()
            .context("output directory")?
            .join(".jrt-cache");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&root)?;
        let profile = job.cache_profile(segment_ms);
        let mut hash = Sha256::new();
        hash.update(key);
        hash.update(serde_json::to_vec(&(addr, segment_ms, profile))?);
        Ok(Self {
            root,
            id: hex::encode(hash.finalize()),
            limit: u64::from(size_gib) << 30,
            ttl: Duration::from_secs(u64::from(minutes) * 60),
        })
    }

    // One short critical section across bridge processes. No network I/O or
    // encoding under the lock. A busy cache is always safe to bypass.
    fn lock(&self) -> Result<File> {
        let lock = File::open(&self.root)?;
        lock.try_lock()?;
        Ok(lock)
    }

    fn entries(&self, mut budget: u64) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        for item in fs::read_dir(&self.root)? {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            // The lock excludes any live staging directory.
            if name.starts_with(".tmp") {
                fs::remove_dir_all(item.path())?;
                continue;
            }
            let parts: Vec<_> = name.split('-').collect();
            let [id, first, end, size] = parts[..] else {
                continue;
            };
            let (Ok(first), Ok(end), Ok(size)) = (first.parse::<i32>(), end.parse(), size.parse())
            else {
                continue;
            };
            // Jellyfin can remove the contents during server startup.
            if !item.path().join(first.to_string()).is_file() {
                fs::remove_dir_all(item.path())?;
                continue;
            }
            let age = item.metadata()?.modified()?.elapsed().unwrap_or_default();
            entries.push(Entry {
                matches: id == self.id,
                path: item.path(),
                first,
                end,
                size,
                age,
            });
        }
        entries.sort_by_key(|e| e.age);
        let mut keep = Vec::new();
        for entry in entries {
            if entry.age > self.ttl || entry.size > budget {
                fs::remove_dir_all(entry.path)?;
            } else {
                budget -= entry.size;
                keep.push(entry);
            }
        }
        Ok(keep)
    }

    pub fn restore(&self, prefix: &str, job: &Job, predict: bool) -> Result<bool> {
        let _lock = self.lock()?;
        let entries = self.entries(self.limit)?;
        let hit = entries
            .iter()
            .filter(|e| {
                e.matches
                    && e.first <= job.first
                    && job.first < e.end
                    && (!predict || e.path.join("complete").is_file())
            })
            .max_by_key(|e| e.end);
        let Some(hit) = hit else { return Ok(false) };
        if !predict {
            // Stage the entire range first. A cleaner or a missing link must
            // never leave a half-restored prefix mixed with a fresh encode.
            let staged = tempfile::tempdir_in(&self.root)?;
            let indices = job.mp4.then_some(-1).into_iter().chain(job.first..hit.end);
            for i in indices.clone() {
                if let Err(err) = fs::hard_link(
                    hit.path.join(i.to_string()),
                    staged.path().join(i.to_string()),
                ) {
                    if err.kind() == std::io::ErrorKind::NotFound {
                        fs::remove_dir_all(&hit.path)?;
                    }
                    return Err(err.into());
                }
            }
            for i in indices {
                fs::rename(
                    staged.path().join(i.to_string()),
                    format!("{prefix}{i}.{}", job.ext()),
                )?;
            }
        }
        eprintln!("Reusing cached segments {}..{}", job.first, hit.end);
        Ok(true)
    }

    pub fn save(&self, prefix: &str, job: &Job, end: i32, complete: bool) -> Result<()> {
        // A later seek cannot safely replace the init segment of a partial fMP4.
        if end <= job.first || (job.mp4 && !complete) {
            return Ok(());
        }
        let _lock = self.lock()?;
        let indices = job.mp4.then_some(-1).into_iter().chain(job.first..end);
        let mut size = 0;
        for i in indices.clone() {
            size += fs::metadata(format!("{prefix}{i}.{}", job.ext()))?.len();
            if size > self.limit {
                return Ok(());
            }
        }
        let path = self
            .root
            .join(format!("{}-{}-{end}-{size}", self.id, job.first));
        if !path.exists() {
            self.entries(self.limit - size)?;
            let staged = tempfile::tempdir_in(&self.root)?;
            for i in indices {
                fs::hard_link(
                    format!("{prefix}{i}.{}", job.ext()),
                    staged.path().join(i.to_string()),
                )?;
            }
            if complete {
                File::create(staged.path().join("complete"))?;
            }
            fs::rename(staged.path(), path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn prune_expired_incomplete_and_oldest_ranges() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = Cache {
            root: dir.path().into(),
            id: "new".into(),
            limit: 24,
            ttl: Duration::from_secs(120),
        };
        for (id, age) in [
            ("expired", cache.ttl.as_secs() + 1),
            ("old", 20),
            ("new", 10),
            ("empty", 1),
        ] {
            let path = cache.root.join(format!("{id}-0-1-8"));
            fs::create_dir(&path)?;
            if id != "empty" {
                fs::write(path.join("0"), [0; 8])?;
            }
            File::open(path)?.set_modified(SystemTime::now() - Duration::from_secs(age))?;
        }
        let kept = cache.entries(cache.limit)?;
        assert_eq!(kept.len(), 2);
        let kept = cache.entries(8)?;
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].path, cache.root.join("new-0-1-8"));
        assert_eq!(fs::read_dir(cache.root)?.count(), 1);
        Ok(())
    }
}
