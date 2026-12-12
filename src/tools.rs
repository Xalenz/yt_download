use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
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

fn data_directory(root: &Path) -> PathBuf {
    let owncast = root.join("OwnCast");
    let previous = root.join("YouTube Audio");
    // Upgrades keep using the existing profile, including its settings and tool lock.
    if !owncast.exists() && previous.is_dir() {
        previous
    } else {
        owncast
    }
}

impl Locations {
    pub fn new() -> Result<Self> {
        let root =
            dirs::data_local_dir().context("Не удалось определить папку данных пользователя")?;
        let data = data_directory(&root);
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

#[derive(Debug)]
pub struct ProcessFailure {
    status: std::process::ExitStatus,
    stderr: String,
}

impl std::fmt::Display for ProcessFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}\n{}", self.status, self.stderr)
    }
}
impl std::error::Error for ProcessFailure {}

#[derive(Clone, Copy, Debug)]
pub enum Problem {
    Folder,
    MissingTool,
    Downloader,
    Process,
    Resolution,
    Container,
    InvalidMedia,
    Timeout,
    Cancelled,
    StopUnconfirmed,
}
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Folder => "Ошибка записи в папку загрузок",
            Self::MissingTool => "Не удалось запустить инструмент",
            Self::Downloader => "Восстановите yt-dlp",
            Self::Process => "Не удалось запустить процесс",
            Self::Resolution => "Нет подходящего разрешения",
            Self::Container => "Контейнер несовместим с потоками",
            Self::InvalidMedia => "Некорректный результат загрузки",
            Self::Timeout => "Превышено время ожидания инструмента",
            Self::StopUnconfirmed => "Не подтверждена остановка всех процессов",
            Self::Cancelled => "Отменено",
        })
    }
}
impl std::error::Error for Problem {}
pub fn yt_dlp(path: &Path) -> Command {
    let mut cmd = command(path);
    cmd.args(["--ignore-config", "--no-plugin-dirs"]);
    cmd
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
            bail!(Problem::Cancelled)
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
            })
            .context(
                if Path::new(cmd.get_program()).file_stem() == Some(std::ffi::OsStr::new("yt-dlp"))
                {
                    Problem::Downloader
                } else {
                    Problem::Process
                },
            )?;
        let (tx, rx) = mpsc::sync_channel(4);
        fn reader(
            pipe: impl Read + Send + 'static,
            stderr: bool,
            limit: u64,
            tx: mpsc::SyncSender<std::io::Result<(bool, String)>>,
        ) {
            thread::spawn(move || {
                let mut input = BufReader::new(pipe);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    let result = (&mut input).take(limit + 1).read_until(b'\n', &mut buf);
                    let item = match result {
                        Ok(0) => break,
                        Ok(n) if n as u64 <= limit => {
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
        reader(
            child.stdout.take().unwrap(),
            false,
            16 * 1024 * 1024,
            tx.clone(),
        );
        reader(child.stderr.take().unwrap(), true, 1024 * 1024, tx);
        let mut last = Instant::now();
        let mut previous = String::new();
        let mut tail = std::collections::VecDeque::new();
        let result = (|| -> Result<()> {
            loop {
                self.check()?;
                if last.elapsed() > timeout {
                    bail!(Problem::Timeout)
                }
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(item) => {
                        let (err, text) = item?;
                        if !err && text != previous {
                            last = Instant::now();
                            previous.clone_from(&text);
                        }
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
                                bail!(ProcessFailure {
                                    status,
                                    stderr: tail.make_contiguous().join("\n")
                                })
                            }
                            return Ok(());
                        }
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        })();
        if result.is_err() {
            stop_process(&mut child).context(Problem::StopUnconfirmed)?;
        }
        result
    }

    pub fn wait_for<T>(&self, rx: mpsc::Receiver<T>, timeout: Duration) -> Result<T> {
        let start = Instant::now();
        loop {
            self.check()?;
            let remaining = timeout
                .checked_sub(start.elapsed())
                .context(Problem::Timeout)?;
            match rx.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(value) => return Ok(value),
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!(Problem::Process),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
        }
    }
}

fn wait_for_exit(child: &mut std::process::Child, timeout: Duration) -> io::Result<bool> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if start.elapsed() >= timeout {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn stop_process(child: &mut std::process::Child) -> Result<()> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    #[cfg(windows)]
    let tree_stopped = env::var_os("SystemRoot").is_some_and(|root| {
        let Ok(mut taskkill) = command(&PathBuf::from(root).join("System32/taskkill.exe"))
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        wait_for_exit(&mut taskkill, Duration::from_secs(5)).unwrap_or_else(|_| {
            let _ = taskkill.kill();
            false
        })
    });
    if child.try_wait()?.is_none() {
        child.kill()?;
        wait_for_exit(child, Duration::from_secs(2))?;
    }
    #[cfg(windows)]
    if !tree_stopped {
        bail!(Problem::StopUnconfirmed)
    }
    Ok(())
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
    fn locates_profile_after_rename() -> Result<()> {
        let root = tempfile::tempdir()?;
        let current = root.path().join("OwnCast");
        let previous = root.path().join("YouTube Audio");
        assert_eq!(data_directory(root.path()), current);
        fs::create_dir(&previous)?;
        assert_eq!(data_directory(root.path()), previous);
        fs::create_dir(&current)?;
        assert_eq!(data_directory(root.path()), current);
        Ok(())
    }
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
    fn repeated_output_times_out() {
        if std::env::var_os("YT_TEST_REPEAT").is_some() {
            for _ in 0..100 {
                println!("unchanged");
                thread::sleep(Duration::from_millis(30));
            }
            return;
        }
        let result = Runner::default().capture(
            command(&std::env::current_exe().unwrap())
                .env("YT_TEST_REPEAT", "1")
                .args([
                    "--exact",
                    "tools::tests::repeated_output_times_out",
                    "--nocapture",
                ]),
            Duration::from_millis(350),
        );
        assert!(matches!(
            result.unwrap_err().downcast_ref::<Problem>(),
            Some(Problem::Timeout)
        ));
    }
    #[test]
    fn waiting_can_time_out_or_be_cancelled() {
        let (_tx, rx) = mpsc::channel::<()>();
        let runner = Runner::default();
        assert!(matches!(
            runner
                .wait_for(rx, Duration::from_millis(10))
                .unwrap_err()
                .downcast_ref::<Problem>(),
            Some(Problem::Timeout)
        ));
        let (_tx, rx) = mpsc::channel::<()>();
        let signal = runner.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            signal.cancel();
        });
        assert!(matches!(
            runner
                .wait_for(rx, Duration::from_secs(2))
                .unwrap_err()
                .downcast_ref::<Problem>(),
            Some(Problem::Cancelled)
        ));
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
        assert!(format!("{:#}", result.unwrap_err()).contains("Отменено"));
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
        assert!(!loc.legacy().exists());
        assert!(!old.exists());
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let locked = fs::File::options()
                .read(true)
                .share_mode(0)
                .open(loc.working())?;
            assert!(crate::updates::install(&loc, true).is_err());
            drop(locked);
            assert!(crate::updates::current(&loc).is_ok());
        }
        fs::write(loc.working(), "bad")?;
        crate::updates::install(&loc, true)?;
        assert_eq!(
            crate::updates::current(&loc)?,
            crate::updates::version(&loc.bundled_yt())?
        );
        Ok(())
    }
}
