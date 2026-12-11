//! A cache hit requires the original file, size and timestamp. Never store source URLs.
use crate::{media::MediaFormat, tools};
use serde::{Deserialize, Serialize};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Default, Serialize, Deserialize)]
struct Record {
    name: String,
    size: u64,
    modified: Option<SystemTime>,
}

pub struct History<'a> {
    pub root: &'a Path,
    pub folder: &'a Path,
    pub format: MediaFormat,
}
impl History<'_> {
    fn record(&self, key: &str) -> PathBuf {
        let mut hash = DefaultHasher::new();
        (self.folder, self.format, key).hash(&mut hash);
        self.root.join(format!("{:016x}.json", hash.finish()))
    }
    pub fn lookup(&self, key: &str) -> Option<PathBuf> {
        let item = tools::read_json::<Record>(&self.record(key)).ok()?;
        let path = self.folder.join(&item.name);
        if path.parent() != Some(self.folder) || path.file_name()?.to_str()? != item.name {
            return None;
        }
        let meta = path.symlink_metadata().ok()?;
        (meta.is_file()
            && item.size > 0
            && meta.len() == item.size
            && Some(meta.modified().ok()?) == item.modified)
            .then_some(path)
    }
    pub fn remember(&self, key: &str, path: &Path) {
        let (Some(name), Ok(meta)) = (path.file_name(), path.metadata()) else {
            return;
        };
        let item = Record {
            name: name.to_string_lossy().into_owned(),
            size: meta.len(),
            modified: meta.modified().ok(),
        };
        let _ = tools::write_json(&self.record(key), &item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{VideoContainer, VideoQuality};
    #[test]
    fn checks_file_and_options() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("movie.mp4");
        std::fs::write(&file, b"fixture").unwrap();
        let mut h = History {
            root: dir.path(),
            folder: dir.path(),
            format: MediaFormat::Video {
                container: VideoContainer::Mp4,
                quality: VideoQuality::P480,
            },
        };
        h.remember("site:123", &file);
        assert_eq!(h.lookup("site:123"), Some(file.clone()));
        assert!(h.lookup("site:456").is_none());
        let prev = h.format;
        h.format = MediaFormat::Video {
            container: VideoContainer::Mp4,
            quality: VideoQuality::P720,
        };
        assert!(h.lookup("site:123").is_none());
        h.format = prev;
        std::fs::write(file, b"changed file").unwrap();
        assert!(h.lookup("site:123").is_none());
    }
}
