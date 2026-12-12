use super::{nonempty, yt_command};
use crate::tools::{self, Runner, ToolPaths};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::time::Duration;
use url::Url;

fn local_ip(ip: std::net::IpAddr) -> bool {
    match ip.to_canonical() {
        std::net::IpAddr::V4(ip) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_broadcast()
                || matches!(
                    ip.octets(),
                    [0, ..] | [100, 64..=127, ..] | [198, 18..=19, ..]
                )
        }
        std::net::IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
        }
    }
}
#[derive(Clone, Debug)]
pub struct Link {
    url: Url,
    pub(super) index: Option<usize>,
    pub(super) identity: Option<String>,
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
        Some(Self {
            url,
            index: None,
            identity: None,
        })
    }
    pub fn as_str(&self) -> &str {
        self.url.as_str()
    }
    pub fn resolves_local(&self, runner: &Runner) -> Result<bool> {
        use std::net::ToSocketAddrs;
        let Some(url::Host::Domain(host)) = self.url.host() else {
            return Ok(false);
        };
        let address = (
            host.to_owned(),
            self.url.port_or_known_default().unwrap_or(443),
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            let result = address
                .to_socket_addrs()
                .map(|mut addresses| addresses.any(|addr| local_ip(addr.ip())));
            let _ = tx.send(result);
        })?;
        Ok(runner.wait_for(rx, Duration::from_secs(15))??)
    }
    pub fn source(&self) -> &str {
        self.url.host_str().unwrap_or_default()
    }
    pub fn local(&self) -> bool {
        match self.url.host() {
            Some(url::Host::Ipv4(ip)) => local_ip(ip.into()),
            Some(url::Host::Ipv6(ip)) => local_ip(ip.into()),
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
    pub fn stable(&self) -> bool {
        self.identity.is_some()
            || (!self.is_playlist() && self.video_id().is_some() && self.index.is_none())
    }
    pub fn key(&self) -> String {
        if let Some(key) = &self.identity {
            return key.clone();
        }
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
        Some(Self {
            url,
            index: None,
            identity: None,
        })
    }
}

pub struct PlaylistEntry {
    pub title: String,
    pub link: Link,
    pub nested: bool,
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
    fn resolve(self, parent: &Link) -> Option<PlaylistEntry> {
        let nested = matches!(self.kind.as_deref(), Some("playlist" | "multi_video"));
        let extractor = self.ie_key.as_deref().or(self.extractor_key.as_deref());
        let identity = resource_id(extractor, self.id.as_deref());
        let fallback = || {
            Some(Link {
                url: parent.url.clone(),
                index: Some(self.playlist_index?),
                identity: identity.clone(),
            })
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
            .filter(|l| l.as_str() != parent.as_str());
        // A local link must go through the normal confirmation, never through an index fallback.
        if nested && link.is_none() {
            return None;
        }
        if link.is_none()
            && extractor == Some("Youtube")
            && let Some(id) = self.id.as_deref().filter(|id| {
                id.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            })
        {
            link = Link::parse(&format!("https://www.youtube.com/watch?v={id}"));
        }
        let mut link = link.or_else(fallback)?;
        link.identity = identity;
        Some(PlaylistEntry {
            nested,
            title: nonempty(self.title)
                .or(self.id)
                .unwrap_or_else(|| "Без названия".to_owned()),
            link,
        })
    }
}
pub(super) fn resource_id(extractor: Option<&str>, id: Option<&str>) -> Option<String> {
    let extractor = extractor?.to_ascii_lowercase();
    if extractor == "generic" || extractor.is_empty() {
        return None;
    }
    Some(format!("{extractor}:{}", id.filter(|v| !v.is_empty())?))
}

pub struct Collection {
    pub entries: Vec<PlaylistEntry>,
    pub partial: bool,
}

pub enum Probe {
    Collection(Collection),
    Single {
        info: tempfile::NamedTempFile,
        identity: Option<String>,
    },
}

// Keep the complete first item only until we know whether this is a collection.
// A direct result is passed back to yt-dlp without extracting its page twice.
pub fn probe(tools: &ToolPaths, link: &Link, runner: &Runner) -> Result<Probe> {
    let mut cmd = yt_command(tools);
    cmd.args([
        "--flat-playlist",
        "--yes-playlist",
        "--skip-download",
        "--dump-json",
        "--print",
        "playlist:collection",
        "--",
        link.as_str(),
    ]);
    read_probe(&mut cmd, link, runner)
}

fn read_probe(cmd: &mut std::process::Command, link: &Link, runner: &Runner) -> Result<Probe> {
    use std::io::Write;
    let mut entries = Vec::new();
    let mut collection = link.is_playlist();
    let mut partial = false;
    let mut single = None;
    runner
        .stream(cmd, Duration::from_secs(120), |line| {
            if line == "collection" {
                collection = true;
                return Ok(());
            }
            let entry: Entry =
                serde_json::from_str(line).context("Не удалось прочитать ответ yt-dlp")?;
            collection |= entry.playlist_index.is_some() || single.is_some();
            if !collection {
                let key = resource_id(entry.extractor_key.as_deref(), entry.id.as_deref());
                single = Some((line.to_owned(), key));
            }
            if let Some(item) = entry.resolve(link) {
                entries.push(item)
            } else if collection {
                partial = true;
            }
            Ok(())
        })
        .or_else(|e| {
            if collection
                && !entries.is_empty()
                && !runner.cancelled()
                && e.is::<tools::ProcessFailure>()
            {
                partial = true;
                Ok(())
            } else {
                Err(e)
            }
        })?;
    if collection {
        if entries.is_empty() {
            bail!("Плейлист пуст или недоступен")
        }
        return Ok(Probe::Collection(Collection { entries, partial }));
    }
    let (json, identity) = single.context("Материал недоступен")?;
    let mut info = tempfile::Builder::new().suffix(".info.json").tempfile()?;
    info.write_all(json.as_bytes())?;
    Ok(Probe::Single { info, identity })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires Python from test-local.py"]
    fn incomplete_playlist() -> Result<()> {
        let page = Link::parse("https://example.org/album").unwrap();
        let runner = Runner::default();
        for code in [0, 1] {
            let mut cmd = std::process::Command::new("python");
            cmd.args([
                "-c",
                &format!(
                    r#"print('collection'); print('{{"id":"1","playlist_index":1}}'); exit({code})"#
                ),
            ]);
            let Probe::Collection(list) = read_probe(&mut cmd, &page, &runner)? else {
                bail!("expected a playlist")
            };
            assert_eq!(list.entries.len(), 1);
            assert_eq!(list.partial, code != 0);
        }
        let mut empty = std::process::Command::new("python");
        empty.args(["-c", "print('collection'); exit(1)"]);
        assert!(read_probe(&mut empty, &page, &runner).is_err());
        Ok(())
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
        assert!(!Link::parse("http://[::ffff:8.8.8.8]").unwrap().local());
        assert!(Link::parse("http://[::ffff:10.0.0.1]").unwrap().local());
        let page = Link::parse("https://example.org/album").unwrap();
        let missing: Entry = serde_json::from_str(r#"{"title":"no usable link"}"#).unwrap();
        assert!(missing.resolve(&page).is_none());
        let e: Entry =
            serde_json::from_str(r#"{"id":"1","playlist_index":4,"title":"Track"}"#).unwrap();
        assert_eq!(e.resolve(&page).unwrap().link.index, Some(4));
        let e: Entry =
            serde_json::from_str(r#"{"id":"23","_type":"url","url":"https://vimeo.com/23"}"#)
                .unwrap();
        assert_eq!(
            e.resolve(&page).unwrap().link.as_str(),
            "https://vimeo.com/23"
        );
        assert_eq!(
            Link::parse("https://youtu.be/abc?si=22").unwrap().key(),
            Link::parse("https://music.youtube.com/watch?v=abc")
                .unwrap()
                .key()
        );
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
}
