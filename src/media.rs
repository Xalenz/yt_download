use std::{
    ffi::OsStr,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use url::Url;

use crate::tools::{Runner, ToolPaths, command};

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub enum AudioFormat {
    #[default]
    Auto,
    Opus,
    Aac,
    Flac,
}

impl AudioFormat {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Opus, Self::Aac, Self::Flac];

    fn arguments(self) -> [&'static str; 4] {
        let (source, codec) = match self {
            Self::Auto => (
                "bestaudio[acodec^=opus]/bestaudio[ext=m4a]/bestaudio/best",
                "best",
            ),
            Self::Opus => ("bestaudio[acodec^=opus]/bestaudio/best", "opus"),
            Self::Aac => ("bestaudio[ext=m4a]/bestaudio/best", "m4a"),
            Self::Flac => ("bestaudio/best", "flac"),
        };
        ["--format", source, "--audio-format", codec]
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub enum VideoQuality {
    Best,
    P2160,
    #[default]
    P1440,
    P1080,
    P720,
    P480,
}

impl VideoQuality {
    pub const ALL: [Self; 6] = [
        Self::Best,
        Self::P2160,
        Self::P1440,
        Self::P1080,
        Self::P720,
        Self::P480,
    ];

    fn height(self) -> Option<u32> {
        Some(match self {
            Self::Best => return None,
            Self::P2160 => 2160,
            Self::P1440 => 1440,
            Self::P1080 => 1080,
            Self::P720 => 720,
            Self::P480 => 480,
        })
    }
    fn format(self) -> String {
        let Some(height) = self.height() else {
            return "bv*+ba/b".to_owned();
        };
        format!(
            "bv*[height<={height}]+ba/b[height<={height}]/bv*[height<=?{height}]+ba/b[height<=?{height}]"
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaFormat {
    Audio(AudioFormat),
    Video {
        quality: VideoQuality,
        container: VideoContainer,
    },
}

impl MediaFormat {
    pub fn is_video(self) -> bool {
        matches!(self, Self::Video { .. })
    }

    pub fn description(self) -> String {
        match self {
            Self::Audio(a) => format!(
                "Музыка · {}",
                match a {
                    AudioFormat::Auto => "Авто",
                    AudioFormat::Opus => "OGG",
                    AudioFormat::Aac => "M4A",
                    AudioFormat::Flac => "FLAC",
                }
            ),
            Self::Video { quality, container } => format!(
                "{} · {}",
                quality.label(),
                container.ext().unwrap_or("Авто").to_uppercase()
            ),
        }
    }
}
impl VideoQuality {
    pub fn label(self) -> &'static str {
        match self {
            Self::Best => "Лучшее",
            Self::P2160 => "2160p",
            Self::P1440 => "1440p",
            Self::P1080 => "1080p",
            Self::P720 => "720p",
            Self::P480 => "480p",
        }
    }
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, Deserialize, serde::Serialize)]
pub enum VideoContainer {
    #[default]
    Auto,
    Mkv,
    Mp4,
    WebM,
}
impl VideoContainer {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Mkv, Self::Mp4, Self::WebM];
    pub fn ext(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Mkv => Some("mkv"),
            Self::Mp4 => Some("mp4"),
            Self::WebM => Some("webm"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Link {
    url: Url,
    index: Option<usize>,
}
impl Link {
    pub fn parse(text: &str) -> Option<Self> {
        let url = Url::parse(text).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        Some(Self { url, index: None })
    }
    pub fn as_str(&self) -> &str {
        self.url.as_str()
    }
    pub fn local(&self) -> bool {
        match self.url.host() {
            Some(url::Host::Ipv4(ip)) => {
                ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
            }
            Some(url::Host::Ipv6(ip)) => {
                ip.is_loopback()
                    || ip.is_unique_local()
                    || ip.is_unicast_link_local()
                    || ip.is_unspecified()
                    || ip.to_ipv4_mapped().is_some()
            }
            Some(url::Host::Domain(d)) => {
                !d.contains('.') || d.ends_with(".local") || d.ends_with(".localhost")
            }
            None => true,
        }
    }
    fn youtube(&self) -> bool {
        matches!(
            self.url.host_str(),
            Some(
                "www.youtube.com"
                    | "youtube.com"
                    | "m.youtube.com"
                    | "music.youtube.com"
                    | "youtu.be"
            )
        )
    }
    fn video_id(&self) -> Option<String> {
        if !self.youtube() {
            return None;
        }
        let mut parts = self.url.path_segments()?;
        let first = parts.next()?;
        let id = if self.url.host_str() == Some("youtu.be") {
            first.to_owned()
        } else {
            match first {
                "watch" => self
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == "v")?
                    .1
                    .into_owned(),
                "shorts" | "live" | "embed" => parts.next()?.to_owned(),
                _ => return None,
            }
        };
        (!id.is_empty()
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
        .then_some(id)
    }
    pub fn is_playlist(&self) -> bool {
        self.youtube()
            && (self.url.path() == "/playlist"
                || self
                    .url
                    .query_pairs()
                    .any(|(k, v)| k == "list" && !v.is_empty()))
    }
    pub fn needs_probe(&self) -> bool {
        self.index.is_none() && (self.is_playlist() || self.video_id().is_none())
    }
    pub fn key(&self) -> String {
        if let Some(i) = self.index {
            return format!("index:{i}:{}", self.as_str());
        }
        if !self.is_playlist()
            && let Some(id) = self.video_id()
        {
            return format!("youtube:{id}");
        }
        self.as_str().to_owned()
    }
    pub fn single_video(&self) -> Option<Self> {
        self.video_id()?;
        let mut url = self.url.clone();
        url.set_query(None);
        url.query_pairs_mut().extend_pairs(
            self.url
                .query_pairs()
                .filter(|(k, _)| k != "list" && k != "index"),
        );
        Some(Self { url, index: None })
    }
}

pub struct PlaylistEntry {
    pub title: String,
    pub link: Link,
}
#[derive(Deserialize)]
struct Entry {
    id: Option<String>,
    title: Option<String>,
    webpage_url: Option<String>,
    url: Option<String>,
    playlist_index: Option<usize>,
    extractor_key: Option<String>,
    ie_key: Option<String>,
    #[serde(rename = "_type")]
    kind: Option<String>,
}
impl Entry {
    fn resolve(self, parent: &Link, position: usize) -> PlaylistEntry {
        let fallback = || Link {
            url: parent.url.clone(),
            index: Some(self.playlist_index.unwrap_or(position)),
        };
        let page = self.webpage_url.as_deref().or({
            if matches!(self.kind.as_deref(), Some("url" | "url_transparent")) {
                self.url.as_deref()
            } else {
                None
            }
        });
        let mut link = page
            .and_then(Link::parse)
            .filter(|l| l.as_str() != parent.as_str() && !l.local());
        if link.is_none()
            && self.ie_key.or(self.extractor_key).as_deref() == Some("Youtube")
            && let Some(id) = self.id.as_deref().filter(|id| {
                id.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            })
        {
            link = Link::parse(&format!("https://www.youtube.com/watch?v={id}"));
        }
        PlaylistEntry {
            title: nonempty(self.title)
                .or(self.id)
                .unwrap_or_else(|| format!("Элемент {position}")),
            link: link.unwrap_or_else(fallback),
        }
    }
}
pub fn playlist(
    tools: &ToolPaths,
    link: &Link,
    runner: &Runner,
) -> Result<Option<Vec<PlaylistEntry>>> {
    let mut entries = Vec::new();
    let mut collection = link.is_playlist();
    runner.stream(
        yt_command(tools).args([
            "--flat-playlist",
            "--yes-playlist",
            "--skip-download",
            "--playlist-end",
            "1001",
            "--print",
            "%(.{id,title,webpage_url,url,playlist_index,extractor_key,ie_key,_type})j",
            "--print",
            "playlist:collection",
            "--",
            link.as_str(),
        ]),
        Duration::from_secs(120),
        |line| {
            if line == "collection" {
                collection = true;
                return Ok(());
            }
            if entries.len() >= 1000 {
                bail!("В списке больше 1000 элементов. Выберите меньшую подборку")
            }
            let entry: Entry = serde_json::from_str(line).context("Не удалось прочитать список")?;
            collection |= entry.playlist_index.is_some();
            entries.push(entry.resolve(link, entries.len() + 1));
            Ok(())
        },
    )?;
    if entries.is_empty() {
        bail!("Плейлист пуст или недоступен")
    }
    Ok((collection || entries.len() > 1).then_some(entries))
}
fn nonempty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.trim().is_empty())
}
pub enum Progress {
    Metadata {
        title: Option<String>,
        duration: Option<f64>,
    },
    Download {
        fraction: f32,
        volume: Option<String>,
    },
    Processing,
    Cover(Vec<u8>),
}

pub enum Download {
    Saved(PathBuf),
    Existing(PathBuf),
    WithoutCover(PathBuf),
}

#[derive(Default, Deserialize)]
struct Metadata {
    id: Option<String>,
    extractor_key: Option<String>,
    height: Option<u32>,
    artist: Option<String>,
    creator: Option<String>,
    uploader: Option<String>,
    channel: Option<String>,
    track: Option<String>,
    title: Option<String>,
    duration: Option<f64>,
}

fn yt_command(tools: &ToolPaths) -> std::process::Command {
    let mut child = command(&tools.yt_dlp);
    child
        .args([
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-js-runtimes",
            "--no-remote-components",
            "--encoding",
            "utf-8",
            "--socket-timeout",
            "15",
            "--ffmpeg-location",
        ])
        .arg(&tools.ffmpeg)
        .arg("--js-runtimes");
    let mut deno = std::ffi::OsString::from("deno:");
    deno.push(&tools.deno);
    child.arg(deno);
    child
}

fn configure(child: &mut std::process::Command, format: MediaFormat) {
    match format {
        MediaFormat::Audio(format) => {
            child.arg("--extract-audio").args(format.arguments());
        }
        MediaFormat::Video { quality, container } => {
            child.arg("--format").arg(quality.format());
            if let Some(ext) = container.ext() {
                child.args(["--merge-output-format", ext, "--remux-video", ext]);
            }
        }
    }
}

fn parse_progress(value: &str) -> Option<Progress> {
    let mut fields = value.split('|').map(str::trim);
    let percent = fields
        .next()?
        .trim_end_matches('%')
        .parse::<f32>()
        .ok()
        .filter(|p| p.is_finite())?;
    let volume = match (fields.next(), fields.next()) {
        (Some(current), Some(total)) if current != "NA" && total != "NA" => {
            Some(format!("{current} из {total}"))
        }
        _ => None,
    };
    Some(Progress::Download {
        fraction: (percent / 100.).clamp(0., 1.),
        volume,
    })
}

pub fn download(
    tools: &ToolPaths,
    link: &Link,
    format: MediaFormat,
    output: &Path,
    runner: &Runner,
    mut progress: impl FnMut(Progress),
) -> Result<Download> {
    fs::create_dir_all(output).with_context(|| format!("Папка загрузок: {}", output.display()))?;
    // Создаём временную папку в папке назначения
    let work = tempfile::Builder::new()
        .prefix(".youtube-audio-")
        .tempdir_in(output)?;

    let thumbnail = work.path().join("media.jpg");
    let mut metadata = Metadata::default();
    let mut media_path = None;
    let mut preview_sent = false;
    let mut child = yt_command(tools);
    configure(&mut child, format);
    child.arg("--paths").arg(work.path()).args([
        "--output",
        "media.%(ext)s",
        "--playlist-items",
        &link.index.unwrap_or(1).to_string(),
    ]);
    child.arg(if link.index.is_some() {
        "--yes-playlist"
    } else {
        "--no-playlist"
    });
    child.args([
        "--no-simulate",
        "--embed-metadata",
        "--write-thumbnail",
        "--convert-thumbnails",
        "jpg",
        "--progress",
        "--newline",
        "--no-colors",
        "--progress-delta",
        "0.2",
        "--progress-template",
        "download:percent:%(progress._percent_str)s|%(progress._downloaded_bytes_str)s|%(progress._total_bytes_str,progress._total_bytes_estimate_str)s",
        "--print",
        "before_dl:info:%(.{artist,creator,uploader,channel,track,title,duration,id,extractor_key,height})j",
        "--print",
        "after_move:file:%(filepath)j",
    ])
    .args(["--", link.as_str()]);
    runner.stream(&mut child, Duration::from_secs(600), |line| {
        if let Some(value) = line.strip_prefix("info:") {
            let loaded: Metadata =
                serde_json::from_str(value).context("Некорректные метаданные")?;
            progress(Progress::Metadata {
                title: loaded.track.as_ref().or(loaded.title.as_ref()).cloned(),
                duration: loaded.duration,
            });
            metadata = loaded;
        } else if let Some(value) = line.strip_prefix("percent:") {
            if let Some(event) = parse_progress(value) {
                progress(event)
            }
            if format.is_video()
                && !preview_sent
                && let Ok(bytes) = preview(&thumbnail)
            {
                preview_sent = true;
                progress(Progress::Cover(bytes));
            }
        } else if let Some(value) = line.strip_prefix("file:") {
            if media_path.is_some() {
                bail!("Получено несколько файлов для одного задания")
            }
            media_path = Some(serde_json::from_str::<PathBuf>(value)?);
        }
        Ok(())
    })?;
    runner.check()?;
    let media_path = media_path.context("Загрузчик не сообщил имя готового файла")?;
    let media_path = media_path.canonicalize()?;
    if media_path.parent() != Some(work.path().canonicalize()?.as_path())
        || media_path.file_stem() != Some(OsStr::new("media"))
    {
        bail!("Загрузчик вернул неожиданный путь к файлу");
    }
    validate_file(&media_path)?;
    if let MediaFormat::Video { quality, .. } = format
        && let Some(limit) = quality.height()
    {
        let height = if let Some(h) = metadata.height {
            h
        } else {
            runner
                .capture(
                    command(&tools.ffprobe)
                        .args([
                            "-v",
                            "error",
                            "-select_streams",
                            "V:0",
                            "-show_entries",
                            "stream=height",
                            "-of",
                            "csv=p=0",
                        ])
                        .arg(&media_path),
                    Duration::from_secs(30),
                )?
                .trim()
                .parse::<u32>()
                .context("Не удалось определить разрешение видео")?
        };
        if height == 0 || height > limit {
            bail!("Requested format: доступно видео {height}p, выбран предел {limit}p")
        }
    }
    let extension = media_path
        .extension()
        .and_then(OsStr::to_str)
        .filter(|ext| valid_extension(ext, format))
        .context("Неожиданный формат файла")?;
    let identity = format!(
        "{}-{}",
        metadata.extractor_key.as_deref().unwrap_or("media"),
        metadata.id.as_deref().unwrap_or("item")
    );
    let artist = nonempty(metadata.artist)
        .or_else(|| nonempty(metadata.creator))
        .or_else(|| nonempty(metadata.uploader))
        .or_else(|| nonempty(metadata.channel))
        .unwrap_or_else(|| "Неизвестный исполнитель".to_owned());
    let title = nonempty(metadata.track)
        .or_else(|| nonempty(metadata.title))
        .or_else(|| nonempty(metadata.id))
        .unwrap_or_else(|| "Без названия".to_owned());
    let saved_extension = if extension == "opus" {
        "ogg"
    } else {
        extension
    };
    let name = safe_name(&format!("{artist} - {title}"));
    let suffix = match format {
        MediaFormat::Video { quality, .. } => format!("{} {}", quality.label(), identity),
        _ => identity,
    };
    let save = |ready: &Path| save_media(ready, output, &name, saved_extension, &suffix, runner);
    if format.is_video() {
        if !preview_sent && let Ok(bytes) = preview(&thumbnail) {
            progress(Progress::Cover(bytes));
        }
        return save(&media_path);
    }
    if !thumbnail.is_file() {
        return save(&media_path);
    }
    progress(Progress::Processing);
    let processed = (|| -> Result<PathBuf> {
        let mut ready = media_path.clone();
        let cover = work.path().join("cover.jpg");
        runner.capture(
            command(&tools.ffmpeg)
                .args(["-hide_banner", "-loglevel", "error", "-i"])
                .arg(&thumbnail)
                .args([
                    "-vf",
                    r"crop=min(iw\,ih):min(iw\,ih),scale=512:512",
                    "-frames:v",
                    "1",
                    "-q:v",
                    "3",
                    "-update",
                    "1",
                ])
                .arg(&cover),
            Duration::from_secs(90),
        )?;
        let image = preview(&cover)?;
        if matches!(extension, "mp3" | "m4a" | "flac" | "ogg" | "opus") {
            let tagged = work.path().join(format!("tagged.{extension}"));
            embed_cover(
                &tools.ffmpeg,
                &ready,
                (&cover, &image),
                &tagged,
                (&artist, &title),
                runner,
            )?;
            validate_file(&tagged)?;
            ready = tagged;
        }
        progress(Progress::Cover(image));
        Ok(ready)
    })();
    match processed {
        Ok(path) => save(&path),
        Err(_) => {
            runner.check()?;
            match save(&media_path)? {
                Download::Saved(p) => Ok(Download::WithoutCover(p)),
                other => Ok(other),
            }
        }
    }
}

fn embed_cover(
    ffmpeg: &Path,
    audio: &Path,
    cover: (&Path, &[u8]),
    output: &Path,
    tags: (&str, &str),
    runner: &Runner,
) -> Result<()> {
    let (cover, image) = cover;
    let (artist, title) = tags;
    let mut child = command(ffmpeg);
    child
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(audio);
    if matches!(
        output.extension().and_then(OsStr::to_str),
        Some("ogg" | "opus")
    ) {
        let tags = cover.with_extension("metadata");

        fs::write(
            &tags,
            format!(
                ";FFMETADATA1\nMETADATA_BLOCK_PICTURE={}\n",
                picture_comment(image)
            ),
        )?;
        child.args(["-f", "ffmetadata", "-i"]).arg(&tags).args([
            "-map",
            "0:a:0",
            "-map_metadata",
            "0",
            "-map_metadata:s:a:0",
            "1",
        ]);
    } else {
        child.arg("-i").arg(cover).args([
            "-map",
            "0:a:0",
            "-map",
            "1:v:0",
            "-c:v",
            "copy",
            "-disposition:v:0",
            "attached_pic",
        ]);
    }
    child
        .args(["-c:a", "copy", "-metadata"])
        .arg(format!("artist={}", ffmpeg_tag(artist)))
        .arg("-metadata")
        .arg(format!("title={}", ffmpeg_tag(title)))
        .arg(output);
    runner.capture(&mut child, Duration::from_secs(600))?;
    Ok(())
}

fn ffmpeg_tag(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(512)
        .collect()
}

fn picture_comment(image: &[u8]) -> String {
    let mut picture = Vec::new();
    picture.extend(3_u32.to_be_bytes());
    picture.extend(10_u32.to_be_bytes());
    picture.extend(b"image/jpeg");
    for field in [0_u32, 512, 512, 24, 0, image.len() as u32] {
        picture.extend(field.to_be_bytes());
    }
    picture.extend(image);
    STANDARD.encode(picture)
}

fn validate_file(path: &Path) -> Result<()> {
    let meta = path.metadata()?;
    if !meta.is_file() || meta.len() == 0 {
        bail!("Результат отсутствует или пуст")
    }
    Ok(())
}
fn preview(path: &Path) -> Result<Vec<u8>> {
    if path.metadata()?.len() > 8 * 1024 * 1024 {
        bail!("Слишком большая обложка")
    }
    Ok(fs::read(path)?)
}
fn valid_extension(ext: &str, format: MediaFormat) -> bool {
    match format {
        MediaFormat::Video { container, .. } => container.ext().map_or_else(
            || {
                matches!(
                    ext,
                    "mp4"
                        | "mkv"
                        | "webm"
                        | "mov"
                        | "flv"
                        | "avi"
                        | "ts"
                        | "m4v"
                        | "3gp"
                        | "ogg"
                        | "ogv"
                        | "mpeg"
                        | "mpg"
                        | "m2ts"
                        | "wmv"
                        | "asf"
                        | "f4v"
                )
            },
            |e| e == ext,
        ),
        MediaFormat::Audio(AudioFormat::Auto) => matches!(
            ext,
            "aac"
                | "flac"
                | "m4a"
                | "mka"
                | "mp3"
                | "ogg"
                | "opus"
                | "webm"
                | "wav"
                | "wma"
                | "alac"
        ),
        MediaFormat::Audio(AudioFormat::Opus) => matches!(ext, "opus" | "ogg"),
        MediaFormat::Audio(AudioFormat::Aac) => ext == "m4a",
        MediaFormat::Audio(AudioFormat::Flac) => ext == "flac",
    }
}
fn identical(a: &Path, b: &Path, runner: &Runner) -> Result<bool> {
    if !b.is_file() || a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let mut left = fs::File::open(a)?;
    let mut right = fs::File::open(b)?;
    let mut x = vec![0; 65536];
    let mut y = vec![0; 65536];
    loop {
        runner.check()?;
        let n = left.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        right.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}
fn save_media(
    ready: &Path,
    folder: &Path,
    name: &str,
    ext: &str,
    suffix: &str,
    runner: &Runner,
) -> Result<Download> {
    let suffix: String = safe_name(suffix).chars().take(44).collect();
    for n in 0..10000 {
        runner.check()?;
        let extra = match n {
            0 => String::new(),
            1 => format!(" [{suffix}]"),
            _ => format!(" [{suffix}] ({n})"),
        };
        let limit = 248usize.saturating_sub(
            folder.to_string_lossy().encode_utf16().count()
                + extra.encode_utf16().count()
                + ext.len()
                + 2,
        );
        if limit < 1 {
            bail!("Папка загрузок: слишком длинный путь")
        }
        let mut budget = limit;
        let base: String = name
            .chars()
            .take_while(|c| {
                if let Some(left) = budget.checked_sub(c.len_utf16()) {
                    budget = left;
                    true
                } else {
                    false
                }
            })
            .collect();
        let destination = folder.join(format!("{}{extra}.{ext}", safe_name(&base)));
        if destination.exists() {
            if identical(ready, &destination, runner)? {
                return Ok(Download::Existing(destination));
            }
            continue;
        }
        match fs::hard_link(ready, &destination) {
            Ok(()) => return Ok(Download::Saved(destination)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => {}
        }
        let mut staged = tempfile::NamedTempFile::new_in(folder)?;
        io::copy(&mut fs::File::open(ready)?, &mut staged)?;
        staged.as_file().sync_all()?;
        runner.check()?;
        match staged.persist_noclobber(&destination) {
            Ok(_) => return Ok(Download::Saved(destination)),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    bail!("Слишком много одноимённых файлов")
}

fn safe_name(value: &str) -> String {
    let name: String = value
        .chars()
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .take(100)
        .collect();
    let trimmed = name.trim().trim_end_matches(['.', ' ']);
    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|p| {
        stem.strip_prefix(p).is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    }) {
        return format!("_{trimmed}");
    }
    if trimmed.is_empty() {
        "Audio".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{capture, tool_file};

    #[test]
    fn container_flags() {
        for quality in VideoQuality::ALL {
            for container in VideoContainer::ALL {
                let mut cmd = std::process::Command::new("yt-dlp");
                let fmt = MediaFormat::Video { quality, container };
                configure(&mut cmd, fmt);
                let args = cmd
                    .get_args()
                    .map(|p| p.to_str().unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(args[1], quality.format());
                match container.ext() {
                    Some(ext) => assert_eq!(
                        args[2..],
                        ["--merge-output-format", ext, "--remux-video", ext]
                    ),
                    None => assert_eq!(args.len(), 2),
                }
                assert!(!valid_extension("exe", fmt));
            }
        }
    }
    #[test]
    fn urls_and_playlist_entries() {
        for url in [
            "javascript:alert(1)",
            "data:,abc",
            "file:///test",
            "https://user:pass@site.com",
        ] {
            assert!(Link::parse(url).is_none())
        }
        assert!(
            Link::parse("http://127.0.0.1:9000/example")
                .unwrap()
                .local()
        );
        let page = Link::parse("https://example.org/album").unwrap();
        let e: Entry =
            serde_json::from_str(r#"{"id":"1","playlist_index":4,"title":"Track"}"#).unwrap();
        assert_eq!(e.resolve(&page, 1).link.index, Some(4));
        let e: Entry =
            serde_json::from_str(r#"{"id":"23","_type":"url","url":"https://vimeo.com/23"}"#)
                .unwrap();
        assert_eq!(e.resolve(&page, 1).link.as_str(), "https://vimeo.com/23");
        assert_eq!(
            Link::parse("https://youtu.be/abc?si=22").unwrap().key(),
            Link::parse("https://music.youtube.com/watch?v=abc")
                .unwrap()
                .key()
        );
    }
    #[test]
    fn malformed_progress_and_names() {
        for line in ["", "NaN%", "inf", "NA|0|NA"] {
            assert!(parse_progress(line).is_none())
        }
        assert!(matches!(
            parse_progress(" 35%|1|3"),
            Some(Progress::Download { fraction: 0.35, .. })
        ));
        assert_eq!(safe_name("CON.mp4"), "_CON.mp4");
        assert_eq!(safe_name(" Тест:?.  "), "Тест__");
    }
    #[test]
    fn empty_and_duplicate_results() -> Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("media.mp4");
        fs::write(&source, b"")?;
        assert!(validate_file(&source).is_err());
        fs::write(&source, b"fixture")?;
        let save = || {
            save_media(
                &source,
                root.path(),
                "test",
                "mp4",
                "id",
                &Runner::default(),
            )
        };
        assert!(matches!(save()?, Download::Saved(_)));
        assert!(matches!(save()?, Download::Existing(_)));
        Ok(())
    }

    #[test]
    #[ignore = "requires bundled tools and a loopback fixture"]
    fn loopback_containers_and_audio() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("bundle/tools");
        let tools = ToolPaths {
            yt_dlp: tool_file(&root, "yt-dlp"),
            ffmpeg: tool_file(&root, "ffmpeg"),
            ffprobe: tool_file(&root, "ffprobe"),
            deno: tool_file(&root, "deno"),
        };
        let folder = tempfile::tempdir()?;
        let base = std::env::var("LOCAL_MEDIA_TEST_URL")?;
        let webm = Link::parse(&format!("{base}/test.webm")).unwrap();
        let mp4 = Link::parse(&format!("{base}/test.mp4")).unwrap();
        let runner = Runner::default();
        assert!(playlist(&tools, &mp4, &runner)?.is_none());
        let formats = VideoContainer::ALL
            .into_iter()
            .map(|container| MediaFormat::Video {
                quality: VideoQuality::P480,
                container,
            })
            .chain(AudioFormat::ALL.into_iter().map(MediaFormat::Audio));
        for (i, fmt) in formats.enumerate() {
            let url = if matches!(
                fmt,
                MediaFormat::Video {
                    container: VideoContainer::WebM,
                    ..
                }
            ) {
                &webm
            } else {
                &mp4
            };
            let dest = folder.path().join(format!("Проверка 100% {i}"));
            let Download::Saved(path) = download(&tools, url, fmt, &dest, &runner, |_| {})? else {
                bail!("Не сохранено")
            };
            let probe = capture(
                command(&tools.ffprobe)
                    .args([
                        "-v",
                        "error",
                        "-show_entries",
                        "stream=codec_type",
                        "-of",
                        "csv=p=0",
                    ])
                    .arg(&path),
            )?;
            assert!(probe.contains("audio"));
            assert_eq!(probe.contains("video"), fmt.is_video());
            eprintln!("{}: {}", fmt.description(), path.display());
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires bundled tools and a public YouTube URL in YOUTUBE_TEST_VIDEO"]
    fn downloads_audio_and_video_to_separate_folders() -> Result<()> {
        let bundle = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("bundle")
            .join("tools");
        let tools = ToolPaths {
            yt_dlp: tool_file(&bundle, "yt-dlp"),
            ffmpeg: tool_file(&bundle, "ffmpeg"),
            ffprobe: tool_file(&bundle, "ffprobe"),
            deno: tool_file(&bundle, "deno"),
        };
        let link = Link::parse(&std::env::var("YOUTUBE_TEST_VIDEO")?)
            .context("Ожидалась ссылка на YouTube")?;
        let folder = tempfile::tempdir()?;
        for (format, directory, extension) in [
            (MediaFormat::Audio(AudioFormat::Opus), "music", "ogg"),
            (
                MediaFormat::Video {
                    quality: VideoQuality::P480,
                    container: VideoContainer::Mkv,
                },
                "video",
                "mkv",
            ),
        ] {
            let destination = folder.path().join(directory);
            let mut reported_progress = false;
            let result = download(
                &tools,
                &link,
                format,
                &destination,
                &Runner::default(),
                |progress| {
                    reported_progress |= matches!(progress, Progress::Download { .. });
                },
            )?;
            let Download::Saved(path) = result else {
                bail!("Ожидался новый файл")
            };
            assert_eq!(path.parent(), Some(destination.as_path()));
            assert_eq!(path.extension(), Some(OsStr::new(extension)));
            assert!(reported_progress);
            let data = capture(
                command(&tools.ffprobe)
                    .args([
                        "-v",
                        "error",
                        "-show_entries",
                        "stream=codec_type,height:stream_disposition=attached_pic",
                        "-of",
                        "json",
                    ])
                    .arg(path),
            )?;
            let info: serde_json::Value = serde_json::from_str(&data)?;
            let streams = info["streams"].as_array().context("Нет потоков")?;
            assert!(streams.iter().any(|stream| stream["codec_type"] == "audio"));
            if format.is_video() {
                assert!(streams.iter().any(|stream| {
                    stream["codec_type"] == "video"
                        && stream["disposition"]["attached_pic"] == 0
                        && stream["height"]
                            .as_u64()
                            .is_some_and(|height| (1..=480).contains(&height))
                }));
            }
        }
        Ok(())
    }

    #[test]
    fn accepts_web_urls_and_preserves_video() {
        assert!(Link::parse("https://www.tiktok.com/@test/video/42").is_some());
        assert!(Link::parse("file:///C:/data").is_none());
        assert!(Link::parse("https://attacker@youtube.com/watch?v=other").is_none());
        let video =
            Link::parse("https://www.youtube.com/watch?v=some-video&list=some-list&index=2")
                .expect("valid YouTube URL");
        assert!(video.is_playlist());
        assert_eq!(
            video.single_video().unwrap().as_str(),
            "https://www.youtube.com/watch?v=some-video"
        );
        assert!(
            Link::parse("https://youtube.com/playlist?list=sample")
                .unwrap()
                .single_video()
                .is_none()
        );
    }

    #[test]
    fn audio_destination_is_never_overwritten() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let source = folder.path().join("audio.opus");
        let destination = folder.path().join("Трек.ogg");
        fs::write(&source, b"new audio")?;
        fs::write(&destination, b"existing audio")?;
        assert!(matches!(
            save_media(
                &source,
                folder.path(),
                "Трек",
                "ogg",
                "id",
                &Runner::default()
            )?,
            Download::Saved(_)
        ));
        assert_eq!(fs::read(destination)?, b"existing audio");
        Ok(())
    }

    #[test]
    #[ignore = "requires FFmpeg and ffprobe from prepare-tools.ps1"]
    fn embeds_square_cover_and_tags_in_audio() -> Result<()> {
        let bundle = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("bundle")
            .join("tools");
        let ffmpeg = crate::tools::tool_file(&bundle, "ffmpeg");
        let ffprobe = crate::tools::tool_file(&bundle, "ffprobe");
        let folder = tempfile::tempdir()?;
        let cover = folder.path().join("cover.jpg");
        capture(
            command(&ffmpeg)
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=blue:s=512x512",
                    "-frames:v",
                    "1",
                    "-update",
                    "1",
                ])
                .arg(&cover),
        )?;

        for extension in ["opus", "m4a", "flac"] {
            let audio = folder.path().join(format!("test.{extension}"));
            capture(
                command(&ffmpeg)
                    .args(["-v", "error", "-f", "lavfi", "-i", "sine=d=0.1"])
                    .arg(&audio),
            )?;
            let tagged = folder.path().join(format!("tagged.{extension}"));
            embed_cover(
                &ffmpeg,
                &audio,
                (&cover, &fs::read(&cover)?),
                &tagged,
                ("Исполнитель", "Название"),
                &Runner::default(),
            )?;
            let data = capture(
                command(&ffprobe)
                    .args([
                        "-v",
                        "error",
                        "-show_streams",
                        "-show_format",
                        "-of",
                        "json",
                    ])
                    .arg(&tagged),
            )?;
            let data: serde_json::Value = serde_json::from_str(&data)?;
            let streams = data["streams"].as_array().context("Нет потоков")?;
            assert!(
                streams
                    .iter()
                    .any(|stream| stream["disposition"]["attached_pic"] == 1
                        && stream["width"] == 512
                        && stream["height"] == 512),
                "{extension}: {data}"
            );
            let tags = if extension == "opus" {
                &streams[0]["tags"]
            } else {
                &data["format"]["tags"]
            };
            assert_eq!(tags["title"], "Название", "{extension}: {data}");
            assert_eq!(tags["artist"], "Исполнитель", "{extension}: {data}");
        }
        Ok(())
    }
}
