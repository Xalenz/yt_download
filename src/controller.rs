use std::{
    cell::RefCell,
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc::{self, Sender},
    thread,
    time::Duration,
};

use anyhow::{Result, ensure};

use slint::{CloseRequestResponse, ComponentHandle, Image, Model, Timer, VecModel};

use crate::{
    AppWindow, QueueRow,
    media::{
        self, AudioFormat, Download, Link, MediaFormat, PlaylistEntry, Progress, VideoContainer,
        VideoQuality,
    },
    queue::*,
    settings::Settings,
    tools::{self, Locations, Runner},
    updates,
};

enum Event {
    Progress(usize, Progress),
    Playlist(usize, Result<Vec<PlaylistEntry>>),
    Track(usize, Result<Download>),
    Checked(Result<String>),
    Updated(Result<String>),
}

struct Controller {
    locations: Locations,
    settings: Settings,
    model: Rc<VecModel<QueueRow>>,
    queue: Queue,
    runner: Runner,
    local_prompt: bool,
    save_timer: Timer,
    playlist: Option<(usize, Vec<PlaylistEntry>)>,
    selected: Option<usize>,

    checking: bool,

    sender: Sender<Event>,
}

pub fn run() -> Result<()> {
    let ui = AppWindow::new()?;
    let locations = Locations::new()?;
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    let settings_path = locations.data.join("settings.json");
    let (mut settings, warning) = match tools::read_json::<Settings>(&settings_path) {
        Ok(settings) => (settings, None),
        Err(error) => {
            let backup = settings_path.with_extension(format!(
                "{}.bak",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos()
            ));
            std::fs::copy(&settings_path, backup)?;
            (Settings::default(), Some(error.to_string()))
        }
    };
    if settings.folder.as_os_str().is_empty() {
        settings.folder = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_default();
    }
    if settings.video_folder.as_os_str().is_empty() {
        settings.video_folder = dirs::video_dir()
            .filter(|path| path != &settings.folder)
            .unwrap_or_else(|| settings.folder.join("YouTube Video"));
    }
    settings.show_mode(&ui);
    if let Some(warning) = warning {
        ui.set_summary(warning.into());
    }

    let (sender, events) = mpsc::channel();
    let model = Rc::new(VecModel::default());
    ui.set_rows(model.clone().into());
    let state = Rc::new(RefCell::new(Controller {
        locations,
        settings,
        model,
        sender,
        queue: Queue::default(),
        runner: Runner::default(),
        local_prompt: false,
        save_timer: Timer::default(),
        playlist: None,
        selected: None,

        checking: false,
    }));
    bind(&ui, &state);

    let weak = ui.as_weak();
    ui.on_poll(move || {
        if let Some(ui) = weak.upgrade() {
            for event in events.try_iter() {
                state.borrow_mut().handle(&ui, event);
            }
        }
    });
    ui.run()?;
    Ok(())
}

fn bind(ui: &AppWindow, state: &Rc<RefCell<Controller>>) {
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_start(move || {
        if let Some(ui) = weak.upgrade() {
            controller.borrow_mut().start(&ui);
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_stop(move || {
        if let Some(ui) = weak.upgrade() {
            controller.borrow_mut().stop(&ui);
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_mode_changed(move |video| {
        if let Some(ui) = weak.upgrade() {
            let mut controller = controller.borrow_mut();
            if controller.settings.video_mode != video {
                controller.remember_visible_folder(&ui);
                controller.settings.video_mode = video;
                controller.settings.show_mode(&ui);
                controller.save_settings(&ui);
            }
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_format_changed(move |index| {
        if let Some(ui) = weak.upgrade() {
            let mut controller = controller.borrow_mut();
            if controller.settings.video_mode {
                let Some(&quality) = VideoQuality::ALL.get(index as usize) else {
                    return;
                };
                controller.settings.video_quality = quality;
            } else {
                let Some(&format) = AudioFormat::ALL.get(index as usize) else {
                    return;
                };
                controller.settings.format = format;
            }
            ui.set_format_index(index);
            controller.save_settings(&ui);
        }
    });
    for (change, bind_callback) in [
        (
            false,
            AppWindow::on_choose_folder as fn(&AppWindow, Box<dyn Fn()>),
        ),
        (
            true,
            AppWindow::on_change_folder as fn(&AppWindow, Box<dyn Fn()>),
        ),
    ] {
        let weak = ui.as_weak();
        let controller = state.clone();
        bind_callback(
            ui,
            Box::new(move || {
                let controller = controller.clone();
                let weak = weak.clone();
                let Some(ui) = weak.upgrade() else { return };
                let (retry, video, initial) = {
                    let controller = controller.borrow();
                    if change {
                        let Some(id) = controller.selected else {
                            return;
                        };
                        let options = &controller.queue.jobs[id].options;
                        (Some(id), options.format.is_video(), options.folder.clone())
                    } else {
                        (
                            None,
                            controller.settings.video_mode,
                            PathBuf::from(ui.get_folder().trim()),
                        )
                    }
                };
                let _ = slint::spawn_local(async move {
                    let result = rfd::AsyncFileDialog::new()
                        .set_directory(initial)
                        .pick_folder()
                        .await;
                    if let (Some(folder), Some(ui)) = (result, weak.upgrade()) {
                        let mut controller = controller.borrow_mut();
                        let path = folder.path().to_owned();
                        if !controller.settings.valid_folder(video, &path) {
                            ui.set_summary("Выберите отдельную папку для этого режима".into());
                            return;
                        }
                        if controller.settings.video_mode == video {
                            ui.set_folder(path.to_string_lossy().as_ref().into());
                        }
                        controller.settings.set_folder(video, path.clone());
                        controller.save_settings(&ui);
                        if let Some(id) = retry {
                            controller.retry(&ui, id, Some(path));
                        }
                    }
                });
            }),
        );
    }
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_open_folder(move || {
        if let Some(ui) = weak.upgrade() {
            let c = controller.borrow();
            let path = c
                .selected
                .and_then(|id| {
                    c.queue
                        .jobs
                        .get(id)?
                        .result
                        .as_ref()?
                        .parent()
                        .map(Path::to_owned)
                })
                .unwrap_or_else(|| PathBuf::from(ui.get_folder().as_str()));
            if let Err(error) = open_folder(&path) {
                ui.set_summary(format!("Не удалось открыть папку: {error}").into());
            }
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_select_row(move |index| {
        if let Some(ui) = weak.upgrade() {
            let mut controller = controller.borrow_mut();
            controller.selected = (index >= 0 && (index as usize) < controller.queue.jobs.len())
                .then_some(index as usize);
            controller.selection(&ui);
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_retry(move || {
        if let Some(ui) = weak.upgrade() {
            let mut controller = controller.borrow_mut();
            if let Some(id) = controller.selected {
                controller.retry(&ui, id, None);
            }
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_skip(move || {
        if let Some(ui) = weak.upgrade() {
            let mut controller = controller.borrow_mut();
            if let Some(id) = controller.selected {
                controller.queue.jobs[id].failure = None;
                controller.row(id, None, "Пропущено", false);
                controller.selection(&ui);
            }
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_playlist_choice(move |choice| {
        if let Some(ui) = weak.upgrade() {
            controller.borrow_mut().playlist_choice(&ui, choice);
        }
    });
    let weak = ui.as_weak();
    ui.on_copy_details(move || {
        if let Some(ui) = weak.upgrade()
            && let Err(error) = arboard::Clipboard::new()
                .and_then(|mut clipboard| clipboard.set_text(ui.get_selected_details().to_string()))
        {
            ui.set_summary(format!("Буфер обмена недоступен: {error}").into());
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_install_update(move |restore| {
        if let Some(ui) = weak.upgrade() {
            controller.borrow().install(&ui, restore)
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_container_changed(move |i| {
        if let Some(ui) = weak.upgrade()
            && let Some(&value) = VideoContainer::ALL.get(i as usize)
        {
            let mut c = controller.borrow_mut();
            c.settings.container = value;
            ui.set_container_index(i);
            c.save_settings(&ui);
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_cancel(move || {
        if let Some(ui) = weak.upgrade() {
            let mut c = controller.borrow_mut();
            if c.playlist.is_some() {
                c.playlist_choice(&ui, 2)
            } else {
                c.runner.cancel();
                ui.set_summary("Отмена…".into())
            }
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_manage(move |action| {
        if let Some(ui) = weak.upgrade() {
            controller.borrow_mut().manage(&ui, action)
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    Timer::single_shot(Duration::from_millis(450), move || {
        if let Some(ui) = weak.upgrade() {
            controller.borrow_mut().check(&ui);
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade() {
            if ui.get_busy() {
                let mut c = controller.borrow_mut();
                if c.queue.stopping {
                    c.runner.cancel()
                } else {
                    c.stop(&ui);
                    ui.set_summary("Повторное закрытие отменит загрузку".into())
                }
                return CloseRequestResponse::KeepWindowShown;
            }
            if ui.get_updating() {
                ui.set_summary("Дождитесь завершения обновления".into());
                return CloseRequestResponse::KeepWindowShown;
            }
            let mut controller = controller.borrow_mut();
            controller.remember_visible_folder(&ui);
            controller.save_timer.stop();
            controller.flush(&ui);
        }
        CloseRequestResponse::HideWindow
    });
}

impl Controller {
    fn remember_visible_folder(&mut self, ui: &AppWindow) -> bool {
        let video = self.settings.video_mode;
        let path = PathBuf::from(ui.get_folder().trim());
        if path.as_path() == self.settings.folder(video)
            || !self.settings.valid_folder(video, &path)
        {
            return false;
        }
        self.settings.set_folder(video, path);
        true
    }

    fn save_settings(&self, ui: &AppWindow) {
        let weak = ui.as_weak();
        let settings = self.settings.clone();
        let path = self.locations.data.join("settings.json");
        self.save_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(300),
            move || {
                if let Err(err) = tools::write_json(&path, &settings)
                    && let Some(ui) = weak.upgrade()
                {
                    ui.set_summary(format!("Не удалось сохранить настройки: {err}").into())
                }
            },
        );
    }
    fn flush(&self, ui: &AppWindow) {
        if let Err(error) =
            tools::write_json(&self.locations.data.join("settings.json"), &self.settings)
        {
            ui.set_summary(format!("Не удалось сохранить настройки: {error:#}").into());
        }
    }

    fn start(&mut self, ui: &AppWindow) {
        if self.queue.active.is_some() || ui.get_updating() {
            return;
        }
        let raw_links = ui.get_links();
        let options = DownloadOptions {
            format: self.settings.media(),
            folder: PathBuf::from(ui.get_folder().trim()),
        };
        if !raw_links.trim().is_empty()
            && !self
                .settings
                .valid_folder(self.settings.video_mode, &options.folder)
        {
            ui.set_summary("Выберите отдельную папку для этого режима".into());
            return;
        }
        let mut seen = self.queue.pending_keys();
        let mut invalid = Vec::new();
        for raw in raw_links.split_whitespace() {
            let raw = raw.trim_matches(['(', ')', '[', ']', '<', '>', ',', ';', '"']);
            if let Some(link) = Link::parse(raw) {
                if seen.insert((link.key(), options.clone())) {
                    let title = link
                        .as_str()
                        .split(['?', '#'])
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    let id = self.add(link, &title, false, options.clone());
                    self.queue.pending.push_back(id);
                }
            } else {
                invalid.push(raw);
            }
        }
        if self.queue.pending.is_empty() {
            ui.set_summary("Вставьте корректную ссылку".into());
            return;
        }
        ui.set_links(invalid.join("\n").into());
        if self.remember_visible_folder(ui) {
            self.save_settings(ui);
        }
        self.resume(ui);
    }

    fn resume(&mut self, ui: &AppWindow) {
        self.queue.resume();
        self.launch_next(ui);
    }

    fn add(&mut self, link: Link, title: &str, single: bool, options: DownloadOptions) -> usize {
        let id = self.queue.jobs.len();
        let media = options.format.description();
        self.queue.jobs.push(Job {
            probe: !single && link.needs_probe(),
            confirmed: false,
            result: None,
            link,
            options,
            failure: None,
        });
        self.model.push(QueueRow {
            title: title.into(),
            media: media.into(),
            status: "В очереди".into(),
            failed: false,
        });
        id
    }

    fn row(&self, id: usize, title: Option<String>, status: &str, failed: bool) {
        if let Some(mut item) = self.model.row_data(id) {
            if let Some(title) = title {
                item.title = title.into();
            }
            if !status.is_empty() {
                item.status = status.into();
            }
            item.failed = failed;
            self.model.set_row_data(id, item);
        }
    }

    fn launch_next(&mut self, ui: &AppWindow) {
        let next = if self.queue.stopping {
            None
        } else {
            self.queue.pending.pop_front()
        };
        let Some(id) = next else {
            self.queue.pending.append(&mut self.queue.paused);
            ui.set_busy(false);
            ui.set_stoppable(false);
            ui.set_has_pending(!self.queue.pending.is_empty());
            let stats = self.queue.stats.summary();
            ui.set_queue_caption(stats.clone().into());
            if self.queue.pending.is_empty() {
                ui.set_progress(1.0);
                ui.set_summary(
                    if self.queue.stats.failed > 0 {
                        "Завершено с ошибками"
                    } else {
                        "Очередь завершена"
                    }
                    .into(),
                );
            } else {
                ui.set_summary(format!("Осталось {}", self.queue.pending.len()).into())
            }
            self.selection(ui);
            return;
        };
        self.queue.active = Some(id);
        ui.set_busy(true);
        ui.set_stoppable(true);
        ui.set_has_pending(false);
        ui.set_has_cover(false);
        ui.set_current_duration("".into());
        ui.set_task_volume("".into());
        ui.set_task_progress(0.0);
        ui.set_queue_caption(format!("{} из {}", self.queue.finished + 1, self.queue.total).into());
        ui.set_progress(self.queue.overall(0.0));
        self.selection(ui);
        let job = &self.queue.jobs[id];
        if job.link.local() && !job.confirmed {
            self.local_prompt = true;
            ui.set_no_list(false);
            ui.set_local_prompt(true);
            ui.set_can_download_video(false);
            ui.set_prompt("Ссылка ведёт в локальную сеть. Продолжить?".into());
            self.playlist = Some((id, Vec::new()));
            return;
        }
        let playlist = job.probe;
        let options = job.options.clone();
        ui.set_current_video(options.format.is_video());
        let status = if playlist {
            "Проверка ссылки"
        } else {
            "Получение данных"
        };
        ui.set_current_title(
            if playlist {
                "Плейлист"
            } else {
                "Получение данных"
            }
            .into(),
        );
        self.row(id, None, status, false);
        ui.set_summary(status.into());
        let (locations, sender, link) = (
            self.locations.clone(),
            self.sender.clone(),
            job.link.clone(),
        );
        self.runner = Runner::default();
        let runner = self.runner.clone();
        thread::spawn(move || {
            let run = || -> Result<Event> {
                let _lock = locations.lock(false)?;
                let tools = locations.resolve();
                for (path, name) in [
                    (&tools.yt_dlp, "yt-dlp"),
                    (&tools.ffmpeg, "ffmpeg"),
                    (&tools.ffprobe, "ffprobe"),
                    (&tools.deno, "Deno"),
                ] {
                    ensure!(
                        path.is_file(),
                        "В комплекте отсутствует {name}: {}",
                        path.display()
                    );
                }
                if playlist {
                    match media::playlist(&tools, &link, &runner) {
                        Ok(Some(entries)) => return Ok(Event::Playlist(id, Ok(entries))),
                        Ok(None) => {}
                        Err(e) => return Ok(Event::Playlist(id, Err(e))),
                    }
                }
                let result = media::download(
                    &tools,
                    &link,
                    options.format,
                    &options.folder,
                    &runner,
                    |progress| {
                        let _ = sender.send(Event::Progress(id, progress));
                    },
                );
                Ok(Event::Track(id, result))
            };
            let event = run().unwrap_or_else(|e| Event::Track(id, Err(e)));
            let _ = sender.send(event);
        });
    }

    fn requeue(&mut self, ui: &AppWindow, id: usize) {
        self.queue.active = None;
        self.queue.pending.push_front(id);
        self.row(id, None, "В очереди", false);
        ui.set_prompt("".into());
        ui.set_local_prompt(false);
        self.local_prompt = false;
        self.launch_next(ui);
    }
    fn stop(&mut self, ui: &AppWindow) {
        self.queue.stopping = true;
        ui.set_stoppable(false);
        if let Some((id, _)) = self.playlist.take() {
            self.requeue(ui, id);
        } else {
            ui.set_summary("Очередь остановится после текущего задания".into());
        }
    }

    fn playlist_choice(&mut self, ui: &AppWindow, choice: i32) {
        let Some((id, entries)) = self.playlist.take() else {
            return;
        };
        ui.set_prompt("".into());
        self.queue.active = None;
        ui.set_local_prompt(false);
        if std::mem::take(&mut self.local_prompt) && choice == 1 {
            self.queue.jobs[id].confirmed = true;
            self.requeue(ui, id);
            return;
        }
        match choice {
            0 => {
                if let Some(link) = self.queue.jobs[id].link.single_video() {
                    self.queue.jobs[id].link = link;
                    self.queue.jobs[id].probe = false;
                    self.queue.pending.push_front(id);
                }
            }
            1 => {
                let options = self.queue.jobs[id].options.clone();
                let mut seen = self.queue.pending_keys();
                let mut jobs = Vec::new();
                for entry in entries {
                    let key = (entry.link.key(), options.clone());
                    if !self.queue.seen.contains(&key) && seen.insert(key) {
                        jobs.push(self.add(entry.link, &entry.title, true, options.clone()));
                    }
                }
                self.row(
                    id,
                    None,
                    &format!("Добавлено элементов: {}", jobs.len()),
                    false,
                );
                self.queue.total = self.queue.total.saturating_sub(1) + jobs.len();
                for id in jobs.into_iter().rev() {
                    self.queue.pending.push_front(id);
                }
            }
            _ => {
                self.row(id, None, "Пропущено", false);
                self.queue.stats.skipped += 1;
                self.queue.finished += 1;
            }
        }
        self.launch_next(ui);
    }

    fn complete(&mut self, ui: &AppWindow) {
        self.queue.active = None;
        self.queue.finished += 1;
        ui.set_progress(self.queue.overall(0.0));
        self.selection(ui);
        self.launch_next(ui);
    }

    fn failed(&mut self, ui: &AppWindow, id: usize, error: anyhow::Error) {
        if self.runner.cancelled() {
            self.queue.stats.cancelled += 1;
            self.row(id, None, "Отменено", false);
            self.complete(ui);
            return;
        }
        self.queue.stats.failed += 1;
        let failure = Failure::classify(&error);
        self.row(id, None, failure.message, true);
        ui.set_current_title(failure.message.into());
        ui.set_summary(failure.message.into());
        ui.set_task_volume("".into());
        ui.set_task_progress(0.0);
        self.queue.jobs[id].failure = Some(failure);
        self.selected = Some(id);
        self.complete(ui);
    }

    fn selection(&self, ui: &AppWindow) {
        let row = self.selected.and_then(|id| self.model.row_data(id));
        let failure = self
            .selected
            .and_then(|id| self.queue.jobs.get(id))
            .and_then(|job| job.failure.as_ref());
        ui.set_selected_row(self.selected.map_or(-1, |id| id as i32));
        ui.set_selected_title(row.map(|row| row.title).unwrap_or_default());
        ui.set_selected_details(
            failure
                .map(|failure| failure.details.as_str())
                .unwrap_or_default()
                .into(),
        );
        let idle = self.queue.active.is_none() && !ui.get_updating();
        ui.set_can_retry(
            idle && failure.is_some_and(|f| matches!(f.action, Action::Retry | Action::Restore)),
        );
        ui.set_can_format(idle && failure.is_some_and(|f| f.action == Action::ChangeFormat));
        ui.set_can_remove(
            idle && self
                .selected
                .is_some_and(|id| self.queue.pending.contains(&id)),
        );
        ui.set_has_errors(idle && self.queue.jobs.iter().any(|job| job.failure.is_some()));
        ui.set_can_skip(failure.is_some());
        ui.set_can_change_folder(
            idle && failure.is_some_and(|failure| failure.action == Action::ChangeFolder),
        );
    }

    fn retry(&mut self, ui: &AppWindow, id: usize, folder: Option<PathBuf>) {
        if self.queue.active.is_some() || ui.get_updating() {
            return;
        }
        let action = if folder.is_some() {
            Action::ChangeFolder
        } else {
            Action::Retry
        };
        if id >= self.queue.jobs.len()
            || self.queue.jobs[id].failure.as_ref().is_none_or(|failure| {
                failure.action != action
                    && !(action == Action::Retry && failure.action == Action::Restore)
            })
        {
            return;
        }
        if let Some(folder) = folder {
            self.queue.jobs[id].options.folder = folder;
        }
        self.retry_ids(ui, VecDeque::from([id]));
    }
    fn retry_ids(&mut self, ui: &AppWindow, ids: VecDeque<usize>) {
        if ids.is_empty() {
            return;
        }
        for &id in &ids {
            self.queue.jobs[id].failure = None;
            self.row(id, None, "В очереди", false)
        }
        self.queue.isolated(ids);
        self.launch_next(ui);
    }
    fn manage(&mut self, ui: &AppWindow, action: i32) {
        if self.queue.active.is_some() || ui.get_updating() {
            return;
        }
        match action {
            0 => {
                let ids = self
                    .queue
                    .jobs
                    .iter()
                    .enumerate()
                    .filter_map(|(i, j)| j.failure.is_some().then_some(i))
                    .collect();
                self.retry_ids(ui, ids);
                return;
            }
            1 | 2 => {
                let mut keep = Vec::new();
                let mut rows = Vec::new();
                let mut remap = vec![0; self.queue.jobs.len()];
                let pending: std::collections::HashSet<_> =
                    self.queue.pending.iter().copied().collect();
                for (id, j) in self.queue.jobs.drain(..).enumerate() {
                    if (action == 1 && !pending.contains(&id) && j.failure.is_none())
                        || (action == 2 && Some(id) == self.selected && pending.contains(&id))
                    {
                        continue;
                    }
                    remap[id] = keep.len();
                    keep.push(j);
                    rows.push(self.model.row_data(id).unwrap());
                }
                if action == 2 {
                    self.queue.pending.retain(|&id| Some(id) != self.selected)
                }
                for id in &mut self.queue.pending {
                    *id = remap[*id]
                }
                self.queue.jobs = keep;
                self.model.set_vec(rows);
                self.selected = None;
                ui.set_has_pending(!self.queue.pending.is_empty());
                ui.set_queue_caption(format!("В очереди: {}", self.queue.pending.len()).into());
                if self.queue.jobs.is_empty() {
                    ui.set_progress(0.);
                    ui.set_summary("Готово к работе".into());
                    ui.set_current_title("".into());
                    ui.set_has_cover(false);
                    ui.set_task_progress(0.)
                }
            }
            3 | 4 => {
                if let Some(id) = self.selected {
                    let job = &mut self.queue.jobs[id];
                    job.options.format = match job.options.format {
                        MediaFormat::Video { quality, .. } => MediaFormat::Video {
                            quality,
                            container: if action == 4 {
                                VideoContainer::Mkv
                            } else {
                                VideoContainer::Auto
                            },
                        },
                        MediaFormat::Audio(_) => MediaFormat::Audio(AudioFormat::Auto),
                    };
                    self.retry_ids(ui, VecDeque::from([id]));
                    return;
                }
            }
            _ => {}
        }
        self.selection(ui);
    }
    fn check(&mut self, ui: &AppWindow) {
        if self.checking || ui.get_updating() {
            return;
        }
        self.checking = true;
        ui.set_can_check(false);
        ui.set_update_status("Проверка версии yt-dlp…".into());
        let (locations, sender) = (self.locations.clone(), self.sender.clone());
        thread::spawn(move || {
            let _ = sender.send(Event::Checked(
                updates::migrate(&locations).and_then(|_| updates::current(&locations)),
            ));
        });
    }

    fn install(&self, ui: &AppWindow, restore: bool) {
        if self.queue.active.is_some() || self.checking || ui.get_updating() {
            return;
        }
        ui.set_updating(true);
        ui.set_can_check(false);
        self.selection(ui);
        ui.set_update_status(
            if restore {
                "Восстановление…"
            } else {
                "Проверка и обновление…"
            }
            .into(),
        );
        let (locations, sender) = (self.locations.clone(), self.sender.clone());
        thread::spawn(move || {
            let _ = sender.send(Event::Updated(updates::install(&locations, restore)));
        });
    }

    fn handle(&mut self, ui: &AppWindow, event: Event) {
        match event {
            Event::Progress(id, progress) if self.queue.active == Some(id) => match progress {
                Progress::Metadata { title, duration } => {
                    if let Some(title) = &title {
                        ui.set_current_title(title.as_str().into());
                    }
                    if let Some(duration) =
                        duration.filter(|value| value.is_finite() && *value >= 0.0)
                    {
                        let seconds = duration as u64;
                        let duration = format!("{:02}:{:02}", seconds / 60, seconds % 60);
                        ui.set_current_duration(duration.as_str().into());
                        if let Some(mut item) = self.model.row_data(id) {
                            item.media = format!(
                                "{} · {duration}",
                                self.queue.jobs[id].options.format.description()
                            )
                            .into();
                            self.model.set_row_data(id, item);
                        }
                    }
                    self.row(id, title, "Скачивание", false);
                    self.selection(ui);
                }
                Progress::Download { fraction, volume } => {
                    let video = self.queue.jobs[id].options.format.is_video();
                    let status = if video {
                        "Скачивание потока"
                    } else {
                        "Скачивание"
                    };
                    self.row(
                        id,
                        None,
                        &format!("{status} · {:.0}%", fraction * 100.0),
                        false,
                    );
                    ui.set_summary(status.into());
                    ui.set_task_progress(fraction);
                    ui.set_task_volume(volume.unwrap_or_default().into());
                    ui.set_progress(ui.get_progress().max(self.queue.overall(fraction * 0.9)));
                }
                Progress::Processing => {
                    self.row(id, None, "Обработка обложки и тегов", false);
                    ui.set_progress(self.queue.overall(0.95));
                }
                Progress::Cover(bytes) => {
                    if let Ok(cover) = Image::load_from_data(&bytes, Some("jpg")) {
                        ui.set_cover(cover);
                        ui.set_has_cover(true);
                    }
                }
            },
            Event::Playlist(id, Ok(entries)) if self.queue.active == Some(id) => {
                if self.queue.stopping {
                    self.requeue(ui, id);
                } else {
                    ui.set_no_list(false);
                    ui.set_can_download_video(self.queue.jobs[id].link.single_video().is_some());
                    ui.set_prompt(format!("Найден плейлист · элементов: {}", entries.len()).into());
                    self.playlist = Some((id, entries));
                }
            }
            Event::Playlist(id, Err(_))
                if self.queue.active == Some(id)
                    && !self.runner.cancelled()
                    && !self.queue.stopping
                    && self.queue.jobs[id].link.single_video().is_some() =>
            {
                ui.set_prompt("Список недоступен. Скачать отдельный ролик?".into());
                ui.set_no_list(true);
                ui.set_can_download_video(true);
                self.playlist = Some((id, vec![]));
            }
            Event::Playlist(id, Err(error)) | Event::Track(id, Err(error))
                if self.queue.active == Some(id) =>
            {
                self.failed(ui, id, error);
            }
            Event::Track(id, Ok(result)) if self.queue.active == Some(id) => {
                let (path, status) = match result {
                    Download::Saved(path) => {
                        self.queue.stats.saved += 1;
                        (path, "Готово")
                    }
                    Download::WithoutCover(path) => {
                        self.queue.stats.saved += 1;
                        self.queue.stats.warnings += 1;
                        (path, "Без обложки")
                    }
                    Download::Existing(path) => {
                        self.queue.stats.existing += 1;
                        (path, "Уже скачано")
                    }
                };
                self.queue.seen.insert(self.queue.jobs[id].key());
                self.queue.jobs[id].result = Some(path.clone());
                let title = path
                    .file_stem()
                    .map(|name| name.to_string_lossy().into_owned());
                self.row(id, title, status, false);
                ui.set_task_progress(1.0);
                ui.set_task_volume("".into());
                self.complete(ui);
            }
            Event::Checked(result) => {
                self.checking = false;
                ui.set_can_check(true);
                ui.set_update_status(
                    match result {
                        Ok(v) => format!("Установлена версия {v}"),
                        Err(err) => format!("Ошибка: {err:#}"),
                    }
                    .into(),
                );
            }
            Event::Updated(result) => {
                ui.set_updating(false);
                ui.set_can_check(true);
                self.selection(ui);
                ui.set_update_status(result.unwrap_or_else(|e| format!("{e:#}")).into());
            }
            _ => {}
        }
    }
}

fn open_folder(path: &Path) -> Result<()> {
    ensure!(path.is_absolute() && path.is_dir(), "Папка не найдена");
    let explorer = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(explorer).arg(path).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_at_windows_scales() -> Result<()> {
        use slint::platform::{
            Platform, WindowAdapter, WindowEvent,
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        };
        struct Backend(Rc<MinimalSoftwareWindow>);
        impl Platform for Backend {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Backend(window.clone())))?;
        let ui = AppWindow::new()?;
        ui.show()?;
        ui.set_can_check(true);
        ui.set_video_mode(true);
        ui.set_format_index(2);
        ui.set_folder("D:\\Видео".into());
        for scale_factor in [1., 1.25, 1.5, 2.] {
            window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
            for (w, h) in [(720., 460.), (860., 520.)] {
                window.set_size(slint::LogicalSize::new(w, h));
                let pixels = window.take_snapshot()?;
                assert_eq!(pixels.width(), (w * scale_factor) as u32);
                assert_eq!(pixels.height(), (h * scale_factor) as u32);
                if scale_factor == 1.
                    && let Some(output) = std::env::var_os("YT_LAYOUT_SNAPSHOTS")
                {
                    std::fs::write(
                        PathBuf::from(output).join(format!("video-{w}.rgba")),
                        pixels.as_bytes(),
                    )?;
                }
            }
        }
        ui.hide()?;
        Ok(())
    }

    #[test]
    fn unavailable_video_offers_skip() {
        let error = anyhow::anyhow!("ERROR: [youtube] zzzzzzzzzzz: This video is unavailable");
        let failure = Failure::classify(&error);
        assert!(failure.action == Action::Skip);
        assert_eq!(failure.message, "Материал недоступен");
    }
}
