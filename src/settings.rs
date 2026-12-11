use crate::{
    AppWindow,
    media::{AudioFormat, MediaFormat, VideoContainer, VideoQuality},
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub folder: PathBuf,
    pub format: AudioFormat,
    pub video_folder: PathBuf,
    pub video_quality: VideoQuality,
    pub container: VideoContainer,
    pub video_mode: bool,
}

impl Settings {
    pub fn folder(&self, video: bool) -> &Path {
        if video {
            &self.video_folder
        } else {
            &self.folder
        }
    }

    pub fn set_folder(&mut self, video: bool, path: PathBuf) {
        if video {
            self.video_folder = path;
        } else {
            self.folder = path;
        }
    }

    pub fn valid_folder(&self, video: bool, path: &Path) -> bool {
        path.is_absolute() && !path.is_file() && normalized(path) != normalized(self.folder(!video))
    }

    pub fn media(&self) -> MediaFormat {
        if self.video_mode {
            MediaFormat::Video {
                quality: self.video_quality,
                container: self.container,
            }
        } else {
            MediaFormat::Audio(self.format)
        }
    }

    pub fn show_mode(&self, ui: &AppWindow) {
        ui.set_video_mode(self.video_mode);
        ui.set_container_index(
            VideoContainer::ALL
                .iter()
                .position(|&c| c == self.container)
                .unwrap_or_default() as i32,
        );
        ui.set_folder(
            self.folder(self.video_mode)
                .to_string_lossy()
                .as_ref()
                .into(),
        );
        let index = match self.media() {
            MediaFormat::Video { quality, .. } => {
                VideoQuality::ALL.iter().position(|&item| item == quality)
            }
            MediaFormat::Audio(format) => AudioFormat::ALL.iter().position(|&item| item == format),
        };
        ui.set_format_index(index.unwrap_or_default() as i32);
    }
}

fn normalized(path: &Path) -> String {
    let mut base = path;
    let mut tail = Vec::new();
    while !base.exists() {
        let (Some(parent), Some(name)) = (base.parent(), base.file_name()) else {
            break;
        };
        tail.push(name);
        base = parent;
    }
    let mut result = base.canonicalize().unwrap_or_else(|_| base.to_owned());
    for name in tail.into_iter().rev() {
        result.push(name)
    }
    result
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_settings() {
        let s: Settings =
            serde_json::from_str(r#"{"folder":"D:\\Music","video_quality":"P720"}"#).unwrap();
        assert_eq!(s.container, VideoContainer::Auto);
        assert!(s.video_quality == VideoQuality::P720);
    }
}
