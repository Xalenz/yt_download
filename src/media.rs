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
mod links;
use links::resource_id;
pub use links::{Collection, Link, PlaylistEntry, Probe, probe};

use crate::tools::{self, Problem, Runner, ToolPaths, command};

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

fn nonempty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.trim().is_empty())
}
pub enum Progress {
    Metadata {
        source: Option<String>,
        identity: Option<String>,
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
    WithoutCover(PathBuf, String),
}

#[derive(Default, Deserialize)]
struct Metadata {
    id: Option<String>,
    extractor_key: Option<String>,
    height: Option<u32>,
    thumbnail: Option<String>,
    #[serde(default)]
    thumbnails: Option<Vec<serde_json::Value>>,
    artist: Option<String>,
    creator: Option<String>,
    uploader: Option<String>,
    channel: Option<String>,
    track: Option<String>,
    title: Option<String>,
    duration: Option<f64>,
}

fn yt_command(tools: &ToolPaths) -> std::process::Command {
    let mut child = tools::yt_dlp(&tools.yt_dlp);
    child
        .args([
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

fn download_command(
    tools: &ToolPaths,
    link: &Link,
    format: MediaFormat,
    work: &Path,
    info: Option<&Path>,
) -> std::process::Command {
    let mut child = yt_command(tools);
    configure(&mut child, format);
    child.arg("--paths").arg(work).args([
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
        "--no-write-thumbnail",
        "--progress",
        "--newline",
        "--no-colors",
        "--progress-delta",
        "0.2",
        "--progress-template",
        "download:percent:%(progress._percent_str)s|%(progress._downloaded_bytes_str)s|%(progress._total_bytes_str,progress._total_bytes_estimate_str)s|%(info.format_id)s",
        "--print",
        "before_dl:parts:%(requested_formats.:.format_id)j",
        "--print",
        "before_dl:info:%(.{artist,creator,uploader,channel,track,title,duration,id,extractor_key,height,thumbnail,thumbnails})j",
        "--print",
        "after_move:file:%(filepath)j",
    ]);
    if let Some(path) = info {
        child.arg("--load-info-json").arg(path);
    } else {
        child.args(["--", link.as_str()]);
    }
    child
}
pub fn download(
    tools: &ToolPaths,
    link: &Link,
    format: MediaFormat,
    output: &Path,
    runner: &Runner,
    info: Option<&Path>,
    mut progress: impl FnMut(Progress),
) -> Result<Download> {
    fs::create_dir_all(output).context(Problem::Folder)?;
    // Создаём временную папку в папке назначения
    let work = tempfile::Builder::new()
        .prefix(".owncast-")
        .tempdir_in(output)
        .context(Problem::Folder)?;

    let mut metadata = Metadata::default();
    let mut media_path = None;

    let mut parts = Vec::<String>::new();
    let mut on_line = |line: &str| -> Result<()> {
        if let Some(value) = line.strip_prefix("parts:") {
            parts = serde_json::from_str(value).unwrap_or_default();
        } else if let Some(value) = line.strip_prefix("info:") {
            let loaded: Metadata =
                serde_json::from_str(value).context("Некорректные метаданные")?;
            progress(Progress::Metadata {
                source: loaded.extractor_key.clone(),
                identity: resource_id(loaded.extractor_key.as_deref(), loaded.id.as_deref()),
                title: loaded.track.as_ref().or(loaded.title.as_ref()).cloned(),
                duration: loaded.duration,
            });
            metadata = loaded;
        } else if let Some(value) = line.strip_prefix("percent:") {
            if let Some(Progress::Download { fraction, volume }) = parse_progress(value) {
                let fraction =
                    stream_progress(&parts, value.rsplit('|').next().unwrap_or(""), fraction);
                progress(Progress::Download { fraction, volume })
            }
        } else if let Some(value) = line.strip_prefix("file:") {
            if media_path.is_some() {
                bail!("Получено несколько файлов для одного задания")
            }
            media_path = Some(serde_json::from_str::<PathBuf>(value)?);
        }
        Ok(())
    };
    let mut cmd = download_command(tools, link, format, work.path(), info);
    runner.stream(&mut cmd, Duration::from_secs(600), &mut on_line)?;
    runner.check()?;
    let path = media_path.context("Загрузчик не сообщил имя готового файла")?;
    let (media_path, extension) =
        validate_result(&path, work.path(), tools, runner, format, metadata.height)?;
    let extension = extension.as_str();
    if link.index.is_some()
        && let (Some(expected), Some(actual)) = (
            &link.identity,
            resource_id(metadata.extractor_key.as_deref(), metadata.id.as_deref()),
        )
        && expected != &actual
    {
        bail!("Порядок элементов коллекции изменился. Заново добавьте ссылку")
    }
    let identity = format!(
        "{}-{}",
        metadata.extractor_key.as_deref().unwrap_or("media"),
        metadata.id.as_deref().unwrap_or("item")
    );
    let artwork = metadata
        .thumbnail
        .as_deref()
        .or_else(|| metadata.thumbnails.as_ref()?.last()?["url"].as_str())
        .map(|url| {
            serde_json::json!({
                "id": "art", "title": "art", "url": url, "thumbnail": url,
                "thumbnails": metadata.thumbnails.as_deref().unwrap_or_default(),
            })
        });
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
    let Some(artwork) = artwork else {
        return save(&media_path);
    };
    if !format.is_video() {
        progress(Progress::Processing);
    }
    let processed = fetch_art(tools, work.path(), &artwork, runner).and_then(|thumbnail| {
        process_art(
            tools,
            &media_path,
            &thumbnail,
            (&artist, &title),
            runner,
            format.is_video(),
            &mut progress,
        )
    });
    match processed {
        Ok(path) => save(&path),
        Err(error) => {
            if matches!(
                error.downcast_ref::<Problem>(),
                Some(Problem::StopUnconfirmed)
            ) {
                return Err(error);
            }
            runner.check()?;
            match save(&media_path)? {
                Download::Saved(path) if !format.is_video() => {
                    Ok(Download::WithoutCover(path, format!("{error:#}")))
                }
                other => Ok(other),
            }
        }
    }
}

// Only the optional image is requested. Never extract the page or download the track again.
fn fetch_art(
    tools: &ToolPaths,
    work: &Path,
    artwork: &serde_json::Value,
    runner: &Runner,
) -> Result<PathBuf> {
    let info = work.join("cover.info.json");
    fs::write(&info, serde_json::to_vec(artwork)?)?;
    let mut cmd = yt_command(tools);
    cmd.arg("--paths")
        .arg(work)
        .args([
            "--skip-download",
            "--write-thumbnail",
            "--output",
            "thumbnail:art.%(ext)s",
            "--load-info-json",
        ])
        .arg(info);
    runner.stream(&mut cmd, Duration::from_secs(45), |_| Ok(()))?;
    fs::read_dir(work)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.file_stem() == Some(OsStr::new("art")) && p.is_file())
        .context("yt-dlp не удалось получить обложку")
}

fn stream_progress(parts: &[String], current: &str, fraction: f32) -> f32 {
    if parts.len() < 2 {
        return fraction;
    }
    let i = parts.iter().position(|v| v == current).unwrap_or(0);
    (i as f32 + fraction) / parts.len() as f32
}

fn validate_result(
    path: &Path,
    work: &Path,
    tools: &ToolPaths,
    runner: &Runner,
    format: MediaFormat,
    height: Option<u32>,
) -> Result<(PathBuf, String)> {
    let path = path.canonicalize()?;
    if path.parent() != Some(work.canonicalize()?.as_path())
        || path.file_stem() != Some(OsStr::new("media"))
    {
        bail!(Problem::InvalidMedia)
    }
    validate_file(&path).context(Problem::InvalidMedia)?;
    let mut ext = path
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let limit = match format {
        MediaFormat::Video { quality, .. } => quality.height(),
        _ => None,
    };
    let unknown = !valid_extension(&ext, format);
    let mut h = height;
    if unknown || (format.is_video() && h.is_none()) {
        let mut probe = command(&tools.ffprobe);
        probe
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "file",
                "-show_entries",
                "stream=codec_type,height:stream_disposition=attached_pic:format=format_name",
                "-of",
                "json",
            ])
            .arg(&path);
        let data = runner
            .capture(&mut probe, Duration::from_secs(30))
            .map_err(|e| {
                if e.is::<Problem>() {
                    e
                } else {
                    e.context(Problem::InvalidMedia)
                }
            })?;
        let json: serde_json::Value = serde_json::from_str(&data)?;
        let streams = json["streams"].as_array().context(Problem::InvalidMedia)?;
        let video = streams
            .iter()
            .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1);
        if format.is_video() != video.is_some()
            || (!format.is_video() && !streams.iter().any(|s| s["codec_type"] == "audio"))
        {
            bail!(Problem::InvalidMedia)
        }
        h = video
            .and_then(|v| v["height"].as_u64())
            .and_then(|n| n.try_into().ok());
        if unknown {
            if !matches!(
                format,
                MediaFormat::Video {
                    container: VideoContainer::Auto,
                    ..
                } | MediaFormat::Audio(AudioFormat::Auto)
            ) {
                bail!(Problem::Container)
            }
            let family = json["format"]["format_name"].as_str().unwrap_or_default();
            ext = match family.split(',').next().unwrap_or_default() {
                "matroska" => {
                    if format.is_video() {
                        "mkv"
                    } else {
                        "mka"
                    }
                }
                "mov" => {
                    if format.is_video() {
                        "mp4"
                    } else {
                        "m4a"
                    }
                }
                "mpegts" => "ts",
                "asf" => {
                    if format.is_video() {
                        "wmv"
                    } else {
                        "wma"
                    }
                }
                e if valid_extension(e, format) => e,
                _ => return Err(Problem::InvalidMedia.into()),
            }
            .to_owned()
        }
    }
    if let Some(limit) = limit
        && !h.is_some_and(|n| n > 0 && n <= limit)
    {
        bail!(Problem::Resolution)
    }
    Ok((path, ext))
}

fn process_art(
    tools: &ToolPaths,
    media: &Path,
    thumbnail: &Path,
    tags: (&str, &str),
    runner: &Runner,
    video: bool,
    progress: &mut impl FnMut(Progress),
) -> Result<PathBuf> {
    let work = thumbnail.parent().context("Нет каталога обложки")?;
    let cover = work.join("cover.jpg");
    let filter = if video {
        "scale=320:180:force_original_aspect_ratio=decrease"
    } else {
        r"crop=min(iw\,ih):min(iw\,ih),scale=512:512"
    };
    runner.capture(
        command(&tools.ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-protocol_whitelist",
                "file",
                "-i",
            ])
            .arg(thumbnail)
            .args(["-vf", filter, "-frames:v", "1", "-q:v", "3", "-update", "1"])
            .arg(&cover),
        Duration::from_secs(90),
    )?;
    let image = preview(&cover)?;
    let mut ready = media.to_owned();
    if !video
        && let Some(ext @ ("mp3" | "m4a" | "flac" | "ogg" | "opus")) =
            media.extension().and_then(OsStr::to_str)
    {
        let tagged = work.join(format!("tagged.{ext}"));
        embed_cover(
            &tools.ffmpeg,
            media,
            (&cover, &image),
            &tagged,
            tags,
            runner,
        )?;
        validate_file(&tagged)?;
        ready = tagged
    }
    progress(Progress::Cover(image));
    Ok(ready)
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
            return Err(anyhow::anyhow!("Слишком длинный путь").context(Problem::Folder));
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
        let mut source = fs::File::open(ready)?;
        loop {
            runner.check()?;
            if io::copy(&mut (&mut source).take(1024 * 1024), &mut staged)? == 0 {
                break;
            }
        }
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
    fn split_stream_progress() {
        let parts = vec!["video".into(), "audio".into()];
        assert_eq!(stream_progress(&parts, "video", 1.), 0.5);
        assert_eq!(stream_progress(&parts, "audio", 0.5), 0.75);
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
        let long = root.path().join("д".repeat(240));
        let Err(error) = save_media(&source, &long, "x", "mp4", "id", &Runner::default()) else {
            bail!("path must be rejected")
        };
        assert!(matches!(
            error.downcast_ref::<Problem>(),
            Some(Problem::Folder)
        ));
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

    fn bundled_tools() -> ToolPaths {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("bundle/tools");
        ToolPaths {
            yt_dlp: tool_file(&root, "yt-dlp"),
            ffmpeg: tool_file(&root, "ffmpeg"),
            ffprobe: tool_file(&root, "ffprobe"),
            deno: tool_file(&root, "deno"),
        }
    }

    #[test]
    #[ignore = "requires local fixtures from test-local.py"]
    fn split_formats_and_broken_art() -> Result<()> {
        let tools = bundled_tools();
        let runner = Runner::default();
        let folder = tempfile::tempdir()?;
        let base = std::env::var("LOCAL_MEDIA_TEST_URL")?;
        let link = Link::parse(&format!("{base}/test.mp4")).unwrap();
        let info = folder.path().join("fixture.info.json");
        let mut record = serde_json::json!({
            "id":"123", "title":"Fixture", "extractor_key":"Fixture", "extractor":"fixture",
            "webpage_url":link.as_str(),
            "formats":[
                {"url":format!("{base}/audio.m4a"), "format_id":"a", "ext":"m4a", "acodec":"aac","vcodec":"none"},
                {"url":format!("{base}/video.mp4"), "format_id":"v1", "ext":"mp4", "acodec":"none","vcodec":"h264","height":240},
                {"url":format!("{base}/large.mp4"), "format_id":"v2", "ext":"mp4", "acodec":"none","vcodec":"h264","height":720}
            ]
        });
        fs::write(&info, serde_json::to_vec(&record)?)?;
        for quality in VideoQuality::ALL {
            let mut values = Vec::new();
            let video = MediaFormat::Video {
                quality,
                container: VideoContainer::Mp4,
            };
            let dest = folder.path().join(quality.label());
            let Download::Saved(path) =
                download(&tools, &link, video, &dest, &runner, Some(&info), |event| {
                    if let Progress::Download { fraction, .. } = event {
                        values.push(fraction)
                    }
                })?
            else {
                bail!("missing video")
            };
            let height = capture(
                command(&tools.ffprobe)
                    .args([
                        "-v",
                        "error",
                        "-select_streams",
                        "v:0",
                        "-show_entries",
                        "stream=height",
                        "-of",
                        "csv=p=0",
                    ])
                    .arg(path),
            )?;
            assert_eq!(
                height.trim(),
                if quality == VideoQuality::P480 {
                    "240"
                } else {
                    "720"
                }
            );
            assert!(
                values.contains(&0.5) && values.last() == Some(&1.) && values.is_sorted(),
                "{values:?}"
            );
        }
        record["thumbnail"] = serde_json::json!(format!("{base}/broken.jpg"));
        fs::write(&info, serde_json::to_vec(&record)?)?;
        let audio = MediaFormat::Audio(AudioFormat::Aac);
        let Download::WithoutCover(path, details) = download(
            &tools,
            &link,
            audio,
            folder.path(),
            &runner,
            Some(&info),
            |_| {},
        )?
        else {
            bail!("expected warning")
        };
        assert!(path.metadata()?.len() > 0 && !details.is_empty());
        for filename in ["missing.jpg", "cover.jpg"] {
            record["thumbnail"] = serde_json::json!(format!("{base}/{filename}"));
            fs::write(&info, serde_json::to_vec(&record)?)?;
            let mut preview = false;
            let result = download(
                &tools,
                &link,
                audio,
                &folder.path().join(filename),
                &runner,
                Some(&info),
                |event| preview |= matches!(event, Progress::Cover(_)),
            )?;
            if filename == "cover.jpg" {
                if let Download::WithoutCover(_, details) = &result {
                    bail!("valid cover failed: {details}");
                }
                assert!(preview && matches!(result, Download::Saved(_)));
            } else {
                assert!(!preview && matches!(result, Download::WithoutCover(_, _)));
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires bundled tools and a loopback fixture"]
    fn loopback_containers_and_audio() -> Result<()> {
        let tools = bundled_tools();
        let folder = tempfile::tempdir()?;
        let base = std::env::var("LOCAL_MEDIA_TEST_URL")?;
        let webm = Link::parse(&format!("{base}/test.webm")).unwrap();
        let mp4 = Link::parse(&format!("{base}/test.mp4")).unwrap();
        let runner = Runner::default();
        let prepare = |link: &Link| -> Result<_> {
            let Probe::Single { info, .. } = probe(&tools, link, &runner)? else {
                bail!("unexpected playlist")
            };
            Ok(info)
        };
        let direct = prepare(&mp4)?;
        let vp9 = prepare(&webm)?;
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
            let info = if url.as_str() == webm.as_str() {
                &vp9
            } else {
                &direct
            };
            let Download::Saved(path) =
                download(&tools, url, fmt, &dest, &runner, Some(info.path()), |_| {})?
            else {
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
        let incompatible = MediaFormat::Video {
            quality: VideoQuality::Best,
            container: VideoContainer::WebM,
        };
        let bad = folder.path().join("incompatible");
        assert!(
            download(
                &tools,
                &mp4,
                incompatible,
                &bad,
                &runner,
                Some(direct.path()),
                |_| {}
            )
            .is_err()
        );
        assert!(fs::read_dir(bad)?.next().is_none());
        Ok(())
    }

    #[test]
    #[ignore = "requires bundled tools and a public YouTube URL in YOUTUBE_TEST_VIDEO"]
    fn downloads_audio_and_video_to_separate_folders() -> Result<()> {
        let tools = bundled_tools();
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
                None,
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
        let ToolPaths {
            ffmpeg, ffprobe, ..
        } = bundled_tools();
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
