// Display only application-generated labels in English. Keep media titles and URLs unchanged.
const LABELS: &[(&str, &str)] = &[
    ("Несовместимый контейнер", "Incompatible container"),
    ("До", "Up to"),
    ("Папка загрузки изменена", "Download folder changed"),
    ("Папка не изменена", "Folder unchanged"),
    ("Готово к работе", "Ready"),
    ("Завершено с ошибками", "Finished with errors"),
    ("Очередь завершена", "Queue finished"),
    (
        "Выберите отдельную папку для этого режима",
        "Choose a separate folder for this mode",
    ),
    ("Не удалось открыть папку", "Could not open folder"),
    ("Буфер обмена недоступен", "Clipboard unavailable"),
    ("Отмена…", "Cancelling…"),
    (
        "Повторное закрытие отменит загрузку",
        "Close again to cancel the download",
    ),
    (
        "Дождитесь завершения обновления",
        "Wait for the update to finish",
    ),
    ("Не удалось сохранить настройки", "Could not save settings"),
    ("Вставьте корректную ссылку", "Enter a valid link"),
    ("Проверка ссылки", "Checking link"),
    ("Получение данных", "Retrieving information"),
    (
        "Очередь остановится после текущего задания",
        "Queue will stop after the current job",
    ),
    ("Повтор пропущен", "Duplicate skipped"),
    ("Добавлено элементов", "Items added"),
    ("Проверка версии yt-dlp…", "Checking yt-dlp version…"),
    ("Восстановление…", "Restoring…"),
    ("Проверка и обновление…", "Checking for updates…"),
    ("Скачивание потока", "Downloading stream"),
    ("Обработка обложки и тегов", "Processing artwork and tags"),
    ("Неполный плейлист", "Partial playlist"),
    ("доступно", "available"),
    (
        "Не подтверждена остановка всех процессов",
        "Could not confirm all processes stopped",
    ),
    (
        "Не удалось открыть выбор папки",
        "Could not open folder picker",
    ),
    ("Найден плейлист", "Playlist found"),
    ("элементов", "items"),
    (
        "Список недоступен. Скачать отдельный ролик?",
        "Playlist unavailable. Download this video?",
    ),
    (
        "Ссылка ведёт в локальную сеть. Продолжить?",
        "This link points to your local network. Continue?",
    ),
    ("Установлена версия", "Installed version"),
    (
        "Восстановлена комплектная версия",
        "Restored bundled version",
    ),
    (
        "Не удалось проверить или установить обновление",
        "Could not check or install update",
    ),
    ("Обновлений нет", "Up to date"),
    ("yt-dlp обновлён", "Updated yt-dlp"),
    ("Восстановите yt-dlp", "Restore yt-dlp"),
    ("Проверьте комплект инструментов", "Check bundled tools"),
    (
        "Не удалось записать файл в папку загрузок",
        "Cannot write to download folder",
    ),
    ("Выберите другое разрешение", "Choose another resolution"),
    ("Контейнер несовместим с потоками", "Incompatible container"),
    ("Получен некорректный файл", "Invalid media file"),
    ("Истекло время ожидания", "Timed out"),
    ("Ссылка не поддерживается", "Unsupported link"),
    ("Требуется авторизация на сайте", "Sign-in required"),
    ("Выберите другой формат", "Choose another format"),
    ("Материал недоступен", "Media unavailable"),
    (
        "Не удалось подключиться к сервису",
        "Cannot connect to service",
    ),
    (
        "Отсутствует компонент загрузчика",
        "Missing downloader component",
    ),
    ("Не удалось обработать ссылку", "Could not process link"),
    ("В очереди", "Queued"),
    ("Скачивание", "Downloading"),
    ("Скачано", "Downloaded"),
    ("Уже скачано", "Already downloaded"),
    ("Уже есть", "Existing"),
    ("Ошибок", "Errors"),
    ("Пропущено", "Skipped"),
    ("Отменено", "Cancelled"),
    ("Без обложки", "Without artwork"),
    ("Осталось", "Remaining"),
    ("Готово", "Done"),
    ("Ошибка", "Error"),
    ("Музыка", "Audio"),
    ("Лучшее", "Best"),
    ("Авто", "Auto"),
    ("Обработано", "Processed"),
    ("АВТО", "AUTO"),
    ("Часть настроек сброшена", "Some settings were reset"),
    (
        "Настройки недоступны. Резервную копию создать не удалось",
        "Settings unavailable. Backup failed",
    ),
];

pub fn english(value: &str) -> String {
    // Diagnostic suffixes may contain paths or external tool output.
    if let Some((label, detail)) = value.split_once(": ") {
        return format!("{}: {detail}", english(label));
    }
    if value.contains(" · ") {
        return value
            .split(" · ")
            .map(english)
            .collect::<Vec<_>>()
            .join(" · ");
    }
    if let Some((done, total)) = value.split_once(" из ") {
        return format!("{} of {total}", english(done));
    }
    for &(source, translation) in LABELS {
        if let Some(rest) = value.strip_prefix(source)
            && (rest.is_empty() || rest.starts_with(' '))
        {
            return format!("{translation}{rest}");
        }
    }
    value.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn translates_status_without_changing_paths() {
        assert_eq!(english("Скачано 12 · Ошибок 2"), "Downloaded 12 · Errors 2");
        assert_eq!(english("В очереди: 3"), "Queued: 3");
        assert_eq!(
            english("Не удалось открыть папку: D:\\Музыка"),
            "Could not open folder: D:\\Музыка"
        );
    }
}
