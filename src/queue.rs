use crate::media::{Link, MediaFormat};
use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
};
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct DownloadOptions {
    pub format: MediaFormat,
    pub folder: PathBuf,
}

pub struct Job {
    pub link: Link,
    pub probe: bool,
    pub confirmed: bool,
    pub result: Option<PathBuf>,
    pub options: DownloadOptions,
    pub failure: Option<Failure>,
}

pub struct Failure {
    pub message: &'static str,
    pub details: String,
    pub action: Action,
}

#[derive(PartialEq, Eq)]
pub enum Action {
    Retry,
    Skip,
    ChangeFolder,
    ChangeFormat,
    Restore,
}

impl Failure {
    pub fn classify(error: &anyhow::Error) -> Self {
        let details = redact(&format!("{error:#}"));
        let lower = details.to_lowercase();
        let (message, action) = if error.chain().any(|cause| {
            cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::StorageFull
                )
            })
        }) || lower.contains("permission denied")
            || lower.contains("no space left")
            || lower.contains("папка загрузок:")
        {
            (
                "Не удалось записать файл в папку загрузок",
                Action::ChangeFolder,
            )
        } else if lower.contains("unsupported url") {
            ("Ссылка не поддерживается", Action::Skip)
        } else if lower.contains("sign in") || lower.contains("login required") {
            ("Требуется авторизация на сайте", Action::Retry)
        } else if [
            "requested format",
            "not supported in container",
            "could not write header",
            "remux",
            "not compatible",
        ]
        .iter()
        .any(|v| lower.contains(v))
        {
            ("Выберите другой формат", Action::ChangeFormat)
        } else if lower.contains("yt-dlp.exe")
            && (lower.contains("не удалось запустить") || lower.contains("отсутствует"))
        {
            ("Восстановите yt-dlp", Action::Restore)
        } else if [
            "private video",
            "video unavailable",
            "video is unavailable",
            "playlist is empty",
            "плейлист пуст",
            "has been removed",
        ]
        .iter()
        .any(|part| lower.contains(part))
        {
            ("Материал недоступен", Action::Skip)
        } else if [
            "timed out",
            "connection",
            "network",
            "unable to download",
            "temporary failure",
        ]
        .iter()
        .any(|part| lower.contains(part))
        {
            ("Не удалось подключиться к сервису", Action::Retry)
        } else if lower.contains("в комплекте отсутствует") {
            ("Отсутствует компонент загрузчика", Action::Retry)
        } else {
            ("Не удалось обработать ссылку", Action::Retry)
        };
        Self {
            message,
            details,
            action,
        }
    }
}

fn redact(text: &str) -> String {
    text.lines()
        .take(24)
        .map(|line| {
            line.split_whitespace()
                .map(|word| {
                    if word.contains("://") {
                        word.split(['?', '#']).next().unwrap_or("")
                    } else {
                        word
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Default)]
pub struct Stats {
    pub saved: usize,
    pub existing: usize,
    pub failed: usize,
    pub skipped: usize,
    pub cancelled: usize,
    pub warnings: usize,
}
impl Stats {
    pub fn summary(&self) -> String {
        let mut s = format!(
            "Скачано {} · Уже есть {} · Ошибок {}",
            self.saved, self.existing, self.failed
        );
        for (name, n) in [
            ("Пропущено", self.skipped),
            ("Отменено", self.cancelled),
            ("Без обложки", self.warnings),
        ] {
            if n > 0 {
                s.push_str(&format!(" · {name} {n}"))
            }
        }
        s
    }
}
#[derive(Default)]
pub struct Queue {
    pub jobs: Vec<Job>,
    pub pending: VecDeque<usize>,
    pub active: Option<usize>,
    pub stopping: bool,
    pub finished: usize,
    pub total: usize,
    pub stats: Stats,
    pub paused: VecDeque<usize>,
    pub seen: HashSet<(String, DownloadOptions)>,
}
impl Queue {
    pub fn pending_keys(&self) -> HashSet<(String, DownloadOptions)> {
        self.pending
            .iter()
            .chain(&self.paused)
            .map(|&id| self.jobs[id].key())
            .collect()
    }
    pub fn resume(&mut self) {
        self.stopping = false;
        self.finished = 0;
        self.total = self.pending.len();
        self.stats = Stats::default();
        self.seen.clear();
    }
    pub fn isolated(&mut self, ids: VecDeque<usize>) {
        self.paused = std::mem::replace(&mut self.pending, ids);
        self.resume()
    }
    pub fn overall(&self, fraction: f32) -> f32 {
        ((self.finished as f32 + fraction) / self.total.max(1) as f32).clamp(0., 1.)
    }
}
impl Job {
    pub fn key(&self) -> (String, DownloadOptions) {
        (self.link.key(), self.options.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolates_retry() {
        let mut q = Queue {
            pending: VecDeque::from([3, 4]),
            ..Default::default()
        };
        q.isolated(VecDeque::from([1]));
        assert_eq!(q.pending, vec![1]);
        assert_eq!(q.paused, vec![3, 4]);
        q.finished = 1;
        assert_eq!(q.overall(0.), 1.);
    }
    #[test]
    fn error_details() {
        let e = Failure::classify(&anyhow::anyhow!(
            "Unsupported URL: https://example.org/x?token=secret"
        ));
        assert!(!e.details.contains("secret"));
        assert!(e.action == Action::Skip);
        let e = Failure::classify(&anyhow::anyhow!("Requested format is not available"));
        assert!(e.action == Action::ChangeFormat);
    }
}
