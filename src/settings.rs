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
    pub english: bool,
}

impl Settings {
    pub fn load(path: &Path) -> (Self, Option<String>) {
        match crate::tools::read_json(path) {
            Ok(value) => (value, None),
            Err(error) => {
                let backup = path.with_extension(format!(
                    "{}.bak",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos()
                ));
                let warning = match std::fs::copy(path, backup) {
                    Ok(_) => format!("Часть настроек сброшена: {error}"),
                    Err(_) => "Настройки недоступны. Резервную копию создать не удалось".into(),
                };
                let mut settings = Self::default();
                if let Ok(serde_json::Value::Object(fields)) = crate::tools::read_json(path) {
                    // Recover each field independently when upgrading from an unknown schema.
                    for (name, value) in fields {
                        let mut merged = serde_json::to_value(&settings).unwrap_or_default();
                        merged[name] = value;
                        if let Ok(next) = serde_json::from_value(merged) {
                            settings = next
                        }
                    }
                }
                (settings, Some(warning))
            }
        }
    }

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

    pub fn show_folders(&self, ui: &AppWindow) {
        ui.set_audio_folder(self.folder.to_string_lossy().as_ref().into());
        ui.set_video_folder(self.video_folder.to_string_lossy().as_ref().into());
    }

    pub fn show_mode(&self, ui: &AppWindow) {
        ui.set_video_mode(self.video_mode);
        ui.set_container_index(
            VideoContainer::ALL
                .iter()
                .position(|&c| c == self.container)
                .unwrap_or_default() as i32,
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
    fn corrupt_or_unknown_settings() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(
            &file,
            r#"{"container":"Future","video_mode":true,"video_quality":"P720"}"#,
        )
        .unwrap();
        let (s, w) = Settings::load(&file);
        assert!(w.is_some() && s.video_mode && s.video_quality == VideoQuality::P720);
        std::fs::write(&file, b"{").unwrap();
        assert!(Settings::load(&file).1.is_some());
        assert!(Settings::load(dir.path()).1.is_some());
    }
    #[test]
    fn folders_survive_restart() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        for (video, name) in [(false, "Музыка"), (true, "Видео")] {
            let folder = dir.path().join(name);
            std::fs::create_dir(&folder)?;
            settings.set_folder(video, folder);
        }
        crate::tools::write_json(&path, &settings)?;
        let (loaded, warning) = Settings::load(&path);
        assert!(warning.is_none());
        for video in [false, true] {
            assert_eq!(loaded.folder(video), settings.folder(video));
            assert!(!loaded.valid_folder(video, settings.folder(!video)));
        }
        Ok(())
    }

    #[test]
    fn old_settings() {
        let s: Settings =
            serde_json::from_str(r#"{"folder":"D:\\Music","video_quality":"P720"}"#).unwrap();
        assert_eq!(s.container, VideoContainer::Auto);
        assert!(s.video_quality == VideoQuality::P720);
    }
}
