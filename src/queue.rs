use crate::{
    media::{Link, MediaFormat, PlaylistEntry},
    tools::Problem,
};
use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
};
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct DownloadOptions {
    pub format: MediaFormat,
    pub folder: PathBuf,
}

#[derive(Clone)]
pub struct Job {
    pub link: Link,
    pub probe: bool,
    pub outcome: Option<Outcome>,
    pub confirmed: bool,
    pub result: Option<PathBuf>,
    pub warning: Option<String>,
    pub options: DownloadOptions,
    pub failure: Option<Failure>,
}

#[derive(Clone)]
pub struct Failure {
    pub message: &'static str,
    pub details: String,
    pub action: Action,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Retry,
    Skip,
    ChangeFolder,
    ChangeFormat,
    ChangeQuality,
    Restore,
}

impl Failure {
    pub fn classify(error: &anyhow::Error) -> Self {
        let raw = format!("{error:#}");
        let lower = raw.to_lowercase();
        let (message, action) = if let Some(problem) = error.downcast_ref::<Problem>() {
            match problem {
                Problem::Downloader => ("Восстановите yt-dlp", Action::Restore),
                Problem::Process | Problem::MissingTool => {
                    ("Проверьте комплект инструментов", Action::Retry)
                }
                Problem::Folder => (
                    "Не удалось записать файл в папку загрузок",
                    Action::ChangeFolder,
                ),
                Problem::Resolution => ("Выберите другое разрешение", Action::ChangeQuality),
                Problem::Container => ("Контейнер несовместим с потоками", Action::ChangeFormat),
                Problem::InvalidMedia => ("Получен некорректный файл", Action::Retry),
                Problem::Timeout => ("Истекло время ожидания", Action::Retry),
                Problem::StopUnconfirmed => {
                    ("Не подтверждена остановка всех процессов", Action::Retry)
                }
                Problem::Cancelled => ("Отменено", Action::Skip),
            }
        } else if error.chain().any(|cause| {
            cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::StorageFull
                )
            })
        }) || lower.contains("permission denied")
            || lower.contains("no space left")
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
            details: redact(&raw),
            action,
        }
    }
}

pub fn redact(text: &str) -> String {
    text.lines()
        .take(24)
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            if [
                "authorization",
                "cookie",
                "bearer ",
                "token",
                "password",
                "secret",
                "api-key",
                "api_key",
                "signature=",
                "sessionid",
                "--proxy",
                "x-auth",
            ]
            .iter()
            .any(|name| lower.contains(name))
            {
                return "[закрытые данные скрыты]".to_owned();
            }
            line.split_whitespace()
                .map(|word| {
                    if word.contains("://") || word.starts_with("www.") {
                        "[ссылка]"
                    } else if word.contains('?') || word.contains('=') {
                        "[параметры]"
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Saved,
    Existing,
    WithoutCover,
    Failed,
    Skipped,
    Cancelled,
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
    pub fn caption(&self) -> String {
        format!("Скачано {}", self.saved)
    }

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
    pub paused: VecDeque<usize>,
}
impl Queue {
    pub fn stats(&self) -> Stats {
        let mut stats = Stats::default();
        for result in self.jobs.iter().filter_map(|j| j.outcome) {
            match result {
                Outcome::Saved => stats.saved += 1,
                Outcome::WithoutCover => {
                    stats.saved += 1;
                    stats.warnings += 1
                }
                Outcome::Existing => stats.existing += 1,
                Outcome::Failed => stats.failed += 1,
                Outcome::Cancelled => stats.cancelled += 1,
                Outcome::Skipped => stats.skipped += 1,
            }
        }
        stats
    }
    pub fn next(&mut self) -> Option<usize> {
        self.active = if self.stopping {
            None
        } else {
            self.pending.pop_front()
        };
        if self.active.is_none() {
            self.pending.append(&mut self.paused)
        }
        self.active
    }
    pub fn finish(&mut self, result: Outcome) {
        let id = self.active.take().expect("active job");
        self.jobs[id].outcome = Some(result);
        self.finished += 1;
    }
    pub fn push(&mut self, link: Link, options: DownloadOptions, probe: bool) -> usize {
        let id = self.jobs.len();
        self.jobs.push(Job {
            probe,
            link,
            options,
            confirmed: false,
            result: None,
            warning: None,
            failure: None,
            outcome: None,
        });
        id
    }
    pub fn expand(&mut self, id: usize, entries: Vec<PlaylistEntry>) -> Vec<(usize, String)> {
        let options = self.jobs[id].options.clone();
        let mut seen = self.pending_keys();
        seen.extend(
            self.jobs
                .iter()
                .filter(|j| j.result.as_ref().is_some_and(|p| p.is_file()))
                .map(Job::key),
        );
        let mut added = Vec::new();
        for entry in entries {
            if seen.insert((entry.link.key(), options.clone())) {
                let i = self.push(entry.link, options.clone(), entry.nested);
                added.push((i, entry.title));
            }
        }
        self.total = self.total.saturating_sub(1) + added.len();
        for (id, _) in added.iter().rev() {
            self.pending.push_front(*id)
        }
        added
    }
    pub fn remove(&mut self, selected: Option<usize>) -> Vec<usize> {
        let mut keep = Vec::new();
        let mut remap = vec![0; self.jobs.len()];
        let pending: HashSet<_> = self.pending.iter().copied().collect();
        for (i, j) in self.jobs.iter().enumerate() {
            let remove = match selected {
                None => !pending.contains(&i) && j.failure.is_none(),
                Some(id) => id == i && pending.contains(&id),
            };
            if !remove {
                remap[i] = keep.len();
                keep.push(i)
            }
        }
        self.pending.retain(|i| Some(*i) != selected);
        for i in &mut self.pending {
            *i = remap[*i]
        }
        let mut ids = keep.iter().copied().peekable();
        let mut i = 0;
        self.jobs.retain(|_| {
            let retain = ids.next_if_eq(&i).is_some();
            i += 1;
            retain
        });
        keep
    }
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
    fn large_mixed_queue_resume_and_remove() {
        use crate::media::{AudioFormat, VideoContainer, VideoQuality};
        let mut q = Queue::default();
        let link = Link::parse("https://example.org/album").unwrap();
        let mut options = DownloadOptions {
            format: MediaFormat::Audio(AudioFormat::Auto),
            folder: PathBuf::from("music"),
        };
        let album = q.push(link.clone(), options.clone(), true);
        options.format = MediaFormat::Video {
            quality: VideoQuality::P480,
            container: VideoContainer::Mp4,
        };
        let video = q.push(link, options, false);
        q.pending.extend([album, video]);
        q.resume();
        assert_eq!(q.next(), Some(album));
        let entries = (1..=1200)
            .map(|n| PlaylistEntry {
                link: Link::parse(&format!("https://example.org/v/{n}")).unwrap(),
                title: n.to_string(),
                nested: false,
            })
            .collect();
        assert_eq!(q.expand(album, entries).len(), 1200);
        let first = q.next().unwrap();
        assert!(!q.jobs[first].options.format.is_video());
        q.finish(Outcome::Failed);
        q.stopping = true;
        assert_eq!(q.next(), None);
        q.jobs[first].outcome = Some(Outcome::Skipped);
        q.resume();
        assert_eq!(q.stats().skipped, 1);
        assert_eq!(q.stats().failed, 0);
        q.remove(Some(video));
        assert_eq!(q.pending.len(), 1199);
        assert!(q.pending.iter().all(|&id| id < q.jobs.len()));
    }
    #[test]
    fn secrets_and_typed_errors() {
        for text in [
            "Authorization: Basic abc",
            "Cookie: abc",
            "token=abc",
            "https://user:abc@example.com/abc",
        ] {
            assert!(!redact(text).contains("abc"))
        }
        let err = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            .context(Problem::Downloader);
        assert!(Failure::classify(&err).action == Action::Restore);
    }
    #[test]
    fn error_details() {
        for kind in [
            std::io::ErrorKind::StorageFull,
            std::io::ErrorKind::PermissionDenied,
        ] {
            let error = std::io::Error::from(kind);
            assert!(Failure::classify(&error.into()).action == Action::ChangeFolder);
        }
        let e = Failure::classify(&anyhow::anyhow!(
            "Unsupported URL: https://example.org/x?token=secret"
        ));
        assert!(!e.details.contains("secret"));
        assert!(e.action == Action::Skip);
        let e = Failure::classify(&anyhow::anyhow!("Requested format is not available"));
        assert!(e.action == Action::ChangeFormat);
    }
}
