use std::{fs, path::Path, time::Duration};

use crate::tools::{Locations, Runner, yt_dlp};
use anyhow::{Context, Result, ensure};

pub fn version(file: &Path) -> Result<String> {
    let output =
        Runner::default().capture(yt_dlp(file).arg("--version"), Duration::from_secs(20))?;
    let version = output.trim();
    ensure!(
        !version.is_empty() && version.len() <= 100 && !version.contains('\n'),
        "Некорректный ответ yt-dlp"
    );
    Ok(version.to_owned())
}

pub fn current(locations: &Locations) -> Result<String> {
    let _lock = locations.lock(false)?;
    version(&locations.resolve().yt_dlp)
}

fn replace(source: &Path, target: &Path) -> Result<String> {
    let expected = version(source)?;
    let temp = tempfile::Builder::new()
        .suffix(".exe")
        .tempfile_in(target.parent().context("Нет папки tools")?)?;
    let path = temp.into_temp_path();
    fs::copy(source, &path)?;
    ensure!(
        version(&path)? == expected,
        "Не удалось проверить копию yt-dlp"
    );
    path.persist(target)?;
    Ok(expected)
}

pub fn migrate(locations: &Locations) -> Result<()> {
    if locations.working().is_file() || !locations.legacy().exists() {
        return Ok(());
    }
    let _lock = locations.lock(true)?;
    if locations.working().is_file() {
        return Ok(());
    }
    #[derive(Default, serde::Deserialize)]
    struct Legacy {
        yt_dlp: Option<String>,
    }
    let active = crate::tools::read_json::<Legacy>(&locations.legacy())?;
    if let Some(name) = active.yt_dlp.filter(|n| {
        n.starts_with("version-") && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    }) {
        let source = crate::tools::tool_file(&locations.data.join("tools").join(name), "yt-dlp");
        if source.is_file() {
            let dir = source
                .parent()
                .context("Не найдена папка предыдущей версии")?;
            if !dir.symlink_metadata()?.is_dir() || !source.symlink_metadata()?.is_file() {
                return Ok(());
            }
            replace(&source, &locations.working())?;
            // Remove only the migrated copy, never unrelated files in a legacy directory.
            if fs::remove_file(&source).is_ok() {
                let _ = fs::remove_dir(dir);
                let _ = fs::remove_file(locations.legacy());
            }
        }
    }
    Ok(())
}

pub fn install(locations: &Locations, restore: bool) -> Result<String> {
    let _lock = locations.lock(true)?;
    let target = locations.working();
    if restore || !target.is_file() {
        let v = replace(&locations.bundled_yt(), &target)?;
        if restore {
            return Ok(format!("Восстановлена комплектная версия {v}"));
        }
    }
    let before = version(&target).context("Восстановите комплектную версию")?;
    let result = Runner::default().capture(
        yt_dlp(&target).args(["--socket-timeout", "15", "-U"]),
        Duration::from_secs(180),
    );
    let after =
        version(&target).context("Не удалось запустить yt-dlp. Восстановите комплектную версию")?;
    result.context("Не удалось проверить или установить обновление")?;
    Ok(if before == after {
        format!("Обновлений нет · {after}")
    } else {
        format!("yt-dlp обновлён · {before} → {after}")
    })
}
