use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

use anyhow::{Context, Result, bail};
use serde::{Serialize, de::DeserializeOwned};

pub struct ToolPaths {
    pub yt_dlp: PathBuf,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub deno: PathBuf,
}

#[derive(Clone)]
pub struct Locations {
    pub data: PathBuf,
    bundled: PathBuf,
}

impl Locations {
    pub fn new() -> Result<Self> {
        let data = dirs::data_local_dir()
            .context("Не удалось определить папку данных пользователя")?
            .join("YouTube Audio");
        let bundled = env::current_exe()?
            .parent()
            .context("Не удалось определить папку программы")?
            .join("tools");
        Ok(Self { data, bundled })
    }

    pub fn legacy(&self) -> PathBuf {
        self.data.join("active-tools.json")
    }
    pub fn working(&self) -> PathBuf {
        tool_file(&self.data.join("tools"), "yt-dlp")
    }
    pub fn bundled_yt(&self) -> PathBuf {
        self.find("yt-dlp")
    }
    pub fn lock(&self, exclusive: bool) -> Result<fs::File> {
        let root = self.data.join("tools");
        fs::create_dir_all(&root)?;
        let file = fs::File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("update.lock"))?;
        if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        }
        .context("Инструменты заняты другим окном")?;
        Ok(file)
    }
    pub fn resolve(&self) -> ToolPaths {
        let working = self.working();
        ToolPaths {
            yt_dlp: if working.is_file() {
                working
            } else {
                self.bundled_yt()
            },
            ffmpeg: self.find("ffmpeg"),
            ffprobe: self.find("ffprobe"),
            deno: self.find("deno"),
        }
    }
    fn find(&self, name: &str) -> PathBuf {
        let bundled = tool_file(&self.bundled, name);
        if bundled.is_file() {
            return bundled;
        }
        #[cfg(debug_assertions)]
        {
            for root in [
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("bundle")
                    .join("tools"),
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("..")
                    .join("Файлы"),
            ] {
                let path = tool_file(&root, name);
                if path.is_file() {
                    return path;
                }
            }
        }
        bundled
    }
}

pub fn tool_file(root: &Path, name: &str) -> PathBuf {
    let mut path = root.join(name);
    if cfg!(windows) {
        path.set_extension("exe");
    }
    path
}

pub fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
pub struct Runner(Arc<AtomicBool>);

impl Runner {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed)
    }
    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
    pub fn check(&self) -> Result<()> {
        if self.cancelled() {
            bail!("Отменено")
        }
        Ok(())
    }

    pub fn capture(&self, cmd: &mut Command, timeout: Duration) -> Result<String> {
        let mut out = String::new();
        self.stream(cmd, timeout, |line| {
            if out.len() + line.len() > 1024 * 1024 {
                bail!("Слишком большой ответ инструмента")
            }
            out.push_str(line);
            out.push('\n');
            Ok(())
        })?;
        Ok(out)
    }

    pub fn stream(
        &self,
        cmd: &mut Command,
        timeout: Duration,
        mut line: impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        self.check()?;
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| {
                format!(
                    "Не удалось запустить {}",
                    cmd.get_program().to_string_lossy()
                )
            })?;
        let (tx, rx) = mpsc::sync_channel(32);
        fn reader(
            pipe: impl Read + Send + 'static,
            stderr: bool,
            tx: mpsc::SyncSender<std::io::Result<(bool, String)>>,
        ) {
            thread::spawn(move || {
                let mut input = BufReader::new(pipe);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    let result = (&mut input)
                        .take(1024 * 1024 + 1)
                        .read_until(b'\n', &mut buf);
                    let item = match result {
                        Ok(0) => break,
                        Ok(n) if n <= 1024 * 1024 => {
                            Ok((stderr, String::from_utf8_lossy(&buf).trim_end().to_owned()))
                        }
                        Ok(_) => Err(std::io::Error::other("Слишком длинная строка ответа")),
                        Err(err) => Err(err),
                    };
                    let failed = item.is_err();
                    if tx.send(item).is_err() || failed {
                        break;
                    }
                }
            });
        }
        reader(child.stdout.take().unwrap(), false, tx.clone());
        reader(child.stderr.take().unwrap(), true, tx);
        let mut last = Instant::now();
        let mut tail = std::collections::VecDeque::new();
        let result = (|| -> Result<()> {
            loop {
                self.check()?;
                if last.elapsed() > timeout {
                    bail!("Превышено время ожидания инструмента")
                }
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(item) => {
                        last = Instant::now();
                        let (err, text) = item?;
                        if err {
                            if tail.len() == 16 {
                                tail.pop_front();
                            }
                            tail.push_back(text.chars().take(1500).collect::<String>());
                        } else {
                            line(&text)?;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        if let Some(status) = child.try_wait()? {
                            if !status.success() {
                                bail!("{status}\n{}", tail.make_contiguous().join("\n"))
                            }
                            return Ok(());
                        }
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        })();
        if result.is_err() && !matches!(child.try_wait(), Ok(Some(_))) {
            #[cfg(windows)]
            if let Some(root) = env::var_os("SystemRoot") {
                let _ = command(&PathBuf::from(root).join("System32/taskkill.exe"))
                    .args(["/T", "/F", "/PID", &child.id().to_string()])
                    .output();
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    }
}
#[cfg(test)]
pub fn capture(command: &mut Command) -> Result<String> {
    Runner::default().capture(command, Duration::from_secs(60))
}
pub fn read_json<T: Default + DeserializeOwned>(path: &Path) -> Result<T> {
    match fs::File::open(path) {
        Ok(file) => serde_json::from_reader(BufReader::new(file))
            .with_context(|| format!("Не удалось прочитать {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error.into()),
    }
}

pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let directory = path.parent().context("У файла нет родительской папки")?;
    fs::create_dir_all(directory)?;
    let mut output = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(&mut output, value)?;
    output.write_all(b"\n")?;
    output.as_file().sync_all()?;
    output.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn update_exclusion() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let loc = Locations {
            data: dir.path().into(),
            bundled: dir.path().into(),
        };
        let shared = loc.lock(false)?;
        assert!(loc.lock(true).is_err());
        drop(shared);
        let _exclusive = loc.lock(true)?;
        assert!(loc.lock(false).is_err());
        Ok(())
    }
    #[test]
    fn broken_legacy_keeps_bundle() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let loc = Locations {
            data: dir.path().into(),
            bundled: dir.path().into(),
        };
        fs::write(loc.legacy(), "not JSON")?;
        assert!(crate::updates::migrate(&loc).is_err());
        assert_eq!(loc.resolve().yt_dlp, loc.bundled_yt());
        Ok(())
    }
    #[test]
    fn cancel_running_process() {
        if std::env::var_os("YT_TEST_SLEEP").is_some() {
            thread::sleep(Duration::from_secs(15));
            return;
        }

        let runner = Runner::default();
        let signal = runner.clone();
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(250));
            signal.cancel()
        });
        let result = runner.capture(
            command(&std::env::current_exe().unwrap())
                .env("YT_TEST_SLEEP", "1")
                .args(["--exact", "tools::tests::cancel_running_process"]),
            Duration::from_secs(5),
        );
        handle.join().unwrap();
        assert!(result.unwrap_err().to_string().contains("Отменено"));
    }
    #[test]
    #[ignore = "requires packaged yt-dlp"]
    fn restore_and_migrate() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let loc = Locations {
            data: dir.path().into(),
            bundled: Path::new(env!("CARGO_MANIFEST_DIR")).join("bundle/tools"),
        };
        let old = dir.path().join("tools/version-example");
        fs::create_dir_all(&old)?;
        fs::copy(loc.bundled_yt(), tool_file(&old, "yt-dlp"))?;
        fs::write(loc.legacy(), r#"{"yt_dlp":"version-example"}"#)?;
        crate::updates::migrate(&loc)?;
        assert_eq!(loc.resolve().yt_dlp, loc.working());
        fs::write(loc.working(), "bad")?;
        crate::updates::install(&loc, true)?;
        assert_eq!(
            crate::updates::current(&loc)?,
            crate::updates::version(&loc.bundled_yt())?
        );
        Ok(())
    }
}
