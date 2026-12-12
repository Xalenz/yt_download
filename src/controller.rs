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

use slint::winit_030::{
    EventResult, WinitWindowAccessor,
    winit::{
        event::WindowEvent,
        keyboard::{KeyCode, ModifiersState, PhysicalKey},
    },
};
use slint::{CloseRequestResponse, ComponentHandle, Image, Model, Timer, VecModel};

use crate::{
    AppWindow, QueueRow,
    media::{
        self, AudioFormat, Download, Link, MediaFormat, PlaylistEntry, Progress, VideoContainer,
        VideoQuality,
    },
    queue::*,
    settings::Settings,
    tools::{self, Locations, Problem, Runner},
    updates,
};

enum Event {
    Progress(usize, Progress),
    Playlist(usize, Result<media::Collection>),
    Track(usize, Result<Download>),
    Local(usize),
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
    let (mut settings, warning) = Settings::load(&settings_path);
    if settings.folder.as_os_str().is_empty() {
        settings.folder = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_default();
    }
    if settings.video_folder.as_os_str().is_empty() {
        settings.video_folder = dirs::video_dir()
            .filter(|path| path != &settings.folder)
            .unwrap_or_else(|| settings.folder.join("OwnCast Video"));
    }
    ui.set_english(settings.english);
    settings.show_mode(&ui);
    settings.show_folders(&ui);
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
    bind_shortcuts(&ui);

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

// Windows reports layout-dependent text for Ctrl shortcuts. Use the physical
// keys, but leave editing, selection and clipboard handling to the focused editor.
fn edit_shortcut(key: PhysicalKey) -> Option<&'static str> {
    match key {
        PhysicalKey::Code(KeyCode::KeyV) => Some("v"),
        PhysicalKey::Code(KeyCode::KeyC) => Some("c"),
        PhysicalKey::Code(KeyCode::KeyX) => Some("x"),
        PhysicalKey::Code(KeyCode::KeyA) => Some("a"),
        PhysicalKey::Code(KeyCode::KeyZ) => Some("z"),
        PhysicalKey::Code(KeyCode::KeyY) => Some("y"),
        _ => None,
    }
}

fn bind_shortcuts(ui: &AppWindow) {
    let weak = ui.as_weak();
    let mut modifiers = ModifiersState::empty();
    ui.window().on_winit_window_event(move |_, event| {
        match event {
            WindowEvent::ModifiersChanged(value) => modifiers = value.state(),
            WindowEvent::Focused(false) => modifiers = ModifiersState::empty(),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state.is_pressed() && modifiers == ModifiersState::CONTROL => {
                if let Some(key) = edit_shortcut(event.physical_key)
                    && let Some(ui) = weak.upgrade()
                    && ui.invoke_edit_links(key.into())
                {
                    return EventResult::PreventDefault;
                }
            }
            _ => {}
        }
        EventResult::Propagate
    });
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
    ui.on_translate(|value| crate::language::english(&value).into());
    let weak = ui.as_weak();
    let controller = state.clone();
    ui.on_language_changed(move |english| {
        if let Some(ui) = weak.upgrade() {
            ui.set_english(english);
            let mut c = controller.borrow_mut();
            c.settings.english = english;
            c.save_settings(&ui);
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    let choose = move |video: bool, retry: Option<usize>, initial: PathBuf| {
        let controller = controller.clone();
        let weak = weak.clone();
        let Some(ui) = weak.upgrade() else { return };
        let open = slint::spawn_local(async move {
            let Some(parent) = weak.upgrade() else { return };
            let Some(mut dialog) = parent
                .window()
                .with_winit_window(|window| rfd::AsyncFileDialog::new().set_parent(window))
            else {
                parent.set_summary("Не удалось открыть выбор папки".into());
                return;
            };
            if let Some(dir) = initial.ancestors().find(|p| p.is_dir()) {
                dialog = dialog.set_directory(dir);
            }
            drop(parent);
            let result = dialog.pick_folder().await;
            if let Some(ui) = weak.upgrade() {
                let Some(folder) = result else {
                    if !ui.get_busy() {
                        ui.set_summary("Папка не изменена".into());
                    }
                    return;
                };
                let mut controller = controller.borrow_mut();
                let path = folder.path().to_owned();
                if !controller.settings.valid_folder(video, &path) {
                    ui.set_summary("Выберите отдельную папку для этого режима".into());
                    return;
                }
                if !ui.get_busy() && retry.is_none() {
                    let status = if path == controller.settings.folder(video) {
                        "Папка не изменена"
                    } else {
                        "Папка загрузки изменена"
                    };
                    ui.set_summary(status.into());
                }
                controller.settings.set_folder(video, path.clone());
                controller.settings.show_folders(&ui);
                controller.save_settings(&ui);
                if let Some(id) = retry {
                    controller.retry(&ui, id, Some(path));
                }
            }
        });
        if open.is_err() {
            ui.set_summary("Не удалось открыть выбор папки".into());
        }
    };
    let pick = choose.clone();
    let controller = state.clone();
    ui.on_choose_folder(move |video| {
        pick(
            video,
            None,
            controller.borrow().settings.folder(video).to_owned(),
        );
    });
    let controller = state.clone();
    ui.on_change_folder(move || {
        let c = controller.borrow();
        if let Some(id) = c.selected {
            let options = &c.queue.jobs[id].options;
            choose(options.format.is_video(), Some(id), options.folder.clone());
        }
    });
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
                .unwrap_or_else(|| c.settings.folder(c.settings.video_mode).to_owned());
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
            if let Some(id) = controller.selected
                && controller.queue.jobs[id].failure.take().is_some()
            {
                controller.queue.jobs[id].outcome = Some(Outcome::Skipped);
                if controller.queue.active.is_none() {
                    let stats = controller.queue.stats();
                    ui.set_full_stats(stats.summary().into());
                    ui.set_queue_caption(stats.caption().into());
                    ui.set_error_count(stats.failed as i32);
                    if stats.failed == 0 && controller.queue.pending.is_empty() {
                        ui.set_summary("Очередь завершена".into())
                    }
                }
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
            let controller = controller.borrow();
            controller.save_timer.stop();
            controller.flush(&ui);
        }
        CloseRequestResponse::HideWindow
    });
}

impl Controller {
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
            folder: self.settings.folder(self.settings.video_mode).to_owned(),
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
                    let id = self.add(link, &title, options.clone());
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
        self.resume(ui);
    }

    fn resume(&mut self, ui: &AppWindow) {
        self.queue.resume();
        self.launch_next(ui);
    }

    fn add(&mut self, link: Link, title: &str, options: DownloadOptions) -> usize {
        let probe = link.needs_probe();
        let id = self.queue.push(link, options, probe);
        self.add_row(id, title);
        id
    }
    fn add_row(&self, id: usize, title: &str) {
        let job = &self.queue.jobs[id];
        let media = format!(
            "{} · {}",
            job.link.source(),
            job.options.format.description()
        );
        self.model.push(QueueRow {
            title: title.into(),
            media: media.into(),
            status: "В очереди".into(),
            failed: false,
        });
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
        let Some(id) = self.queue.next() else {
            ui.set_busy(false);
            ui.set_stoppable(false);
            ui.set_has_pending(!self.queue.pending.is_empty());
            let totals = self.queue.stats();
            ui.set_full_stats(totals.summary().into());
            ui.set_queue_caption(totals.caption().into());
            ui.set_error_count(totals.failed as i32);
            if self.queue.pending.is_empty() {
                ui.set_progress(1.0);
                ui.set_summary(
                    if totals.failed > 0 {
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
        ui.set_busy(true);
        ui.set_stoppable(true);
        ui.set_has_pending(false);
        ui.set_has_cover(false);
        ui.set_current_duration("".into());
        ui.set_task_volume("".into());
        ui.set_task_progress(0.0);
        let stats = self.queue.stats();
        ui.set_full_stats(stats.summary().into());
        ui.set_error_count(stats.failed as i32);
        ui.set_queue_caption(
            format!("Обработано {} из {}", self.queue.finished, self.queue.total).into(),
        );
        ui.set_progress(self.queue.overall(0.0));
        self.selection(ui);
        let job = &self.queue.jobs[id];
        ui.set_current_video(job.options.format.is_video());
        let status = if job.probe {
            "Проверка ссылки"
        } else {
            "Получение данных"
        };
        ui.set_current_title("".into());
        self.row(id, None, status, false);
        ui.set_summary(status.into());
        let (locations, sender) = (self.locations.clone(), self.sender.clone());
        self.runner = Runner::default();
        let runner = self.runner.clone();
        let job = job.clone();
        thread::spawn(move || {
            let event = run_job(id, &job, &locations, &runner, &sender)
                .unwrap_or_else(|e| Event::Track(id, Err(e)));
            let _ = sender.send(event);
        });
    }

    fn requeue(&mut self, ui: &AppWindow, id: usize) {
        self.queue.active = None;
        self.queue.pending.push_front(id);
        self.row(id, None, "В очереди", false);
        ui.set_partial_list(false);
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
        ui.set_partial_list(false);
        ui.set_prompt("".into());
        self.queue.active = None;
        ui.set_local_prompt(false);
        if std::mem::take(&mut self.local_prompt) && choice == 1 {
            self.queue.jobs[id].confirmed = true;
            self.requeue(ui, id);
            return;
        }
        match choice {
            3 => {
                self.requeue(ui, id);
                return;
            }
            0 => {
                if let Some(link) = self.queue.jobs[id].link.single_video() {
                    let key = (link.key(), self.queue.jobs[id].options.clone());
                    if self.queue.pending_keys().contains(&key)
                        || self.queue.jobs.iter().any(|j| {
                            j.result.as_ref().is_some_and(|p| p.is_file()) && j.key() == key
                        })
                    {
                        self.queue.jobs[id].outcome = Some(Outcome::Skipped);
                        self.queue.finished += 1;
                        self.row(id, None, "Повтор пропущен", false);
                        self.launch_next(ui);
                        return;
                    }
                    self.queue.jobs[id].link = link;
                    self.queue.jobs[id].probe = false;
                    self.queue.pending.push_front(id);
                }
            }
            1 => {
                let added = self.queue.expand(id, entries);
                for (i, title) in &added {
                    self.add_row(*i, title)
                }
                self.row(
                    id,
                    None,
                    &format!("Добавлено элементов: {}", added.len()),
                    false,
                );
            }
            _ => {
                self.row(id, None, "Пропущено", false);
                self.queue.jobs[id].outcome = Some(Outcome::Skipped);
                self.queue.finished += 1;
            }
        }
        self.launch_next(ui);
    }

    fn complete(&mut self, ui: &AppWindow, result: Outcome) {
        self.queue.finish(result);
        ui.set_progress(self.queue.overall(0.0));
        self.selection(ui);
        self.launch_next(ui);
    }

    fn failed(&mut self, ui: &AppWindow, id: usize, error: anyhow::Error) {
        if matches!(error.downcast_ref::<Problem>(), Some(Problem::Cancelled)) {
            self.row(id, None, "Отменено", false);
            self.complete(ui, Outcome::Cancelled);
            return;
        }
        let mut failure = Failure::classify(&error);
        if failure.action == Action::ChangeFormat
            && self.queue.jobs[id].options.format.is_video()
            && failure.details.to_lowercase().contains("requested format")
        {
            failure.action = Action::ChangeQuality;
            failure.message = "Выберите другое разрешение"
        }
        self.row(id, None, failure.message, true);
        ui.set_current_title(failure.message.into());
        ui.set_summary(failure.message.into());
        ui.set_task_volume("".into());
        ui.set_task_progress(0.0);
        self.queue.jobs[id].failure = Some(failure);
        self.selected.get_or_insert(id);
        self.complete(ui, Outcome::Failed);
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
                .or_else(|| {
                    self.selected
                        .and_then(|id| self.queue.jobs[id].warning.as_deref())
                })
                .unwrap_or_default()
                .into(),
        );
        let idle = self.queue.active.is_none() && !ui.get_updating();
        ui.set_can_retry(
            idle && failure.is_some_and(|f| matches!(f.action, Action::Retry | Action::Restore)),
        );
        ui.set_can_format(idle && failure.is_some_and(|f| f.action == Action::ChangeFormat));
        ui.set_can_restore(
            idle && !self.checking && failure.is_some_and(|f| f.action == Action::Restore),
        );
        ui.set_can_quality(idle && failure.is_some_and(|f| f.action == Action::ChangeQuality));
        ui.set_selected_video(
            self.selected
                .is_some_and(|id| self.queue.jobs[id].options.format.is_video()),
        );
        ui.set_can_remove(
            idle && self
                .selected
                .is_some_and(|id| self.queue.pending.contains(&id)),
        );
        ui.set_has_errors(idle && self.queue.jobs.iter().any(|job| job.failure.is_some()));
        ui.set_can_skip(idle && failure.is_some());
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
            self.queue.jobs[id].outcome = None;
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
                let remove = if action == 2 {
                    let Some(id) = self.selected else { return };
                    Some(id)
                } else {
                    None
                };
                let rows: Vec<_> = self
                    .queue
                    .remove(remove)
                    .into_iter()
                    .filter_map(|i| self.model.row_data(i))
                    .collect();
                self.model.set_vec(rows);
                self.selected = None;
                let stats = self.queue.stats();
                ui.set_full_stats(stats.summary().into());
                ui.set_error_count(stats.failed as i32);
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
            3..=5 => {
                if let Some(id) = self.selected {
                    let job = &mut self.queue.jobs[id];
                    job.options.format = match job.options.format {
                        MediaFormat::Video { quality, container } => MediaFormat::Video {
                            quality: if action == 5 {
                                VideoQuality::Best
                            } else {
                                quality
                            },
                            container: if action == 5 {
                                container
                            } else if action == 4 {
                                VideoContainer::Mkv
                            } else {
                                VideoContainer::Auto
                            },
                        },
                        MediaFormat::Audio(_) => MediaFormat::Audio(AudioFormat::Auto),
                    };
                    if let Some(mut row) = self.model.row_data(id) {
                        row.media = job.options.format.description().into();
                        self.model.set_row_data(id, row);
                    }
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
                Progress::Metadata {
                    title,
                    duration,
                    source,
                    ..
                } => {
                    if let Some(title) = &title {
                        ui.set_current_title(title.as_str().into());
                    }
                    let mut description = self.queue.jobs[id].options.format.description();
                    if let Some(source) = source {
                        description = format!("{source} · {description}")
                    }
                    if let Some(duration) =
                        duration.filter(|value| value.is_finite() && *value >= 0.0)
                    {
                        let seconds = duration as u64;
                        let duration = format!("{:02}:{:02}", seconds / 60, seconds % 60);
                        ui.set_current_duration(duration.as_str().into());
                        description.push_str(&format!(" · {duration}"));
                    }
                    if let Some(mut item) = self.model.row_data(id) {
                        item.media = description.into();
                        self.model.set_row_data(id, item);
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
            Event::Playlist(id, Ok(media::Collection { entries, partial }))
                if self.queue.active == Some(id) =>
            {
                if self.runner.cancelled() {
                    self.failed(ui, id, Problem::Cancelled.into());
                } else if self.queue.stopping {
                    self.requeue(ui, id);
                } else {
                    ui.set_no_list(false);
                    ui.set_can_download_video(self.queue.jobs[id].link.single_video().is_some());
                    ui.set_partial_list(partial);
                    let label = if partial {
                        "Неполный плейлист · доступно"
                    } else {
                        "Найден плейлист · элементов"
                    };
                    ui.set_prompt(format!("{label}: {}", entries.len()).into());
                    self.playlist = Some((id, entries));
                }
            }
            Event::Playlist(id, Err(ref err))
                if !matches!(
                    err.downcast_ref::<Problem>(),
                    Some(Problem::StopUnconfirmed)
                ) && self.queue.active == Some(id)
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
                let (path, status, outcome) = match result {
                    Download::Saved(p) => (p, "Готово", Outcome::Saved),
                    Download::WithoutCover(p, details) => {
                        self.queue.jobs[id].warning = Some(redact(&details));
                        (p, "Без обложки", Outcome::WithoutCover)
                    }
                    Download::Existing(p) => (p, "Уже скачано", Outcome::Existing),
                };
                self.queue.jobs[id].result = Some(path.clone());
                let title = path
                    .file_stem()
                    .map(|name| name.to_string_lossy().into_owned());
                self.row(id, title, status, false);
                ui.set_task_progress(1.0);
                ui.set_task_volume("".into());
                self.complete(ui, outcome);
            }
            Event::Local(id) if self.queue.active == Some(id) => {
                if self.queue.stopping {
                    self.requeue(ui, id)
                } else if self.runner.cancelled() {
                    self.failed(ui, id, Problem::Cancelled.into())
                } else {
                    self.local_prompt = true;
                    ui.set_no_list(false);
                    ui.set_local_prompt(true);
                    ui.set_can_download_video(false);
                    ui.set_prompt("Ссылка ведёт в локальную сеть. Продолжить?".into());
                    self.playlist = Some((id, vec![]));
                }
            }
            Event::Checked(result) => {
                self.checking = false;
                ui.set_can_check(true);
                self.selection(ui);
                ui.set_update_status(
                    match result {
                        Ok(v) => format!("Установлена версия {v}"),
                        Err(err) => redact(&format!("Ошибка: {err:#}")),
                    }
                    .into(),
                );
            }
            Event::Updated(result) => {
                ui.set_updating(false);
                ui.set_can_check(true);
                self.selection(ui);
                ui.set_update_status(result.unwrap_or_else(|e| redact(&format!("{e:#}"))).into());
            }
            _ => {}
        }
    }
}

fn run_job(
    id: usize,
    job: &Job,
    locations: &Locations,
    runner: &Runner,
    sender: &Sender<Event>,
) -> Result<Event> {
    runner.check()?;
    let (link, options) = (&job.link, &job.options);
    if !job.confirmed && (link.local() || link.resolves_local(runner)?) {
        return Ok(Event::Local(id));
    }
    runner.check()?;
    let _lock = locations.lock(false)?;
    let tools = locations.resolve();
    for (path, name) in [
        (&tools.yt_dlp, "yt-dlp"),
        (&tools.ffmpeg, "ffmpeg"),
        (&tools.ffprobe, "ffprobe"),
        (&tools.deno, "Deno"),
    ] {
        if !path.is_file() {
            return Err(
                anyhow::anyhow!("Отсутствует {name}: {}", path.display()).context(
                    if name == "yt-dlp" {
                        Problem::Downloader
                    } else {
                        Problem::MissingTool
                    },
                ),
            );
        }
    }
    let root = locations.data.join("history");
    let history = crate::history::History {
        root: &root,
        folder: &options.folder,
        format: options.format,
    };
    let key = link.key();
    let stable = link.stable();
    if stable && let Some(path) = history.lookup(&key) {
        return Ok(Event::Track(id, Ok(Download::Existing(path))));
    }
    let mut info = None;
    let mut canonical = None;
    if job.probe {
        match media::probe(&tools, link, runner) {
            Ok(media::Probe::Collection(entries)) => {
                return Ok(Event::Playlist(id, Ok(entries)));
            }
            Ok(media::Probe::Single {
                info: file,
                identity,
            }) => {
                if let Some(path) = identity.as_deref().and_then(|k| history.lookup(k)) {
                    return Ok(Event::Track(id, Ok(Download::Existing(path))));
                }
                canonical = identity;
                info = Some(file);
            }
            Err(e) => return Ok(Event::Playlist(id, Err(e))),
        }
    }
    let result = media::download(
        &tools,
        link,
        options.format,
        &options.folder,
        runner,
        info.as_ref().map(|f| f.path()),
        |progress| {
            if let Progress::Metadata {
                identity: Some(identity),
                ..
            } = &progress
            {
                canonical = Some(identity.clone())
            }
            let _ = sender.send(Event::Progress(id, progress));
        },
    );
    if let Ok(Download::Saved(path) | Download::Existing(path) | Download::WithoutCover(path, _)) =
        &result
    {
        if stable {
            history.remember(&key, path)
        }
        if let Some(canonical) = canonical.filter(|k| k != &key) {
            history.remember(&canonical, path)
        }
    }
    Ok(Event::Track(id, result))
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
            Clipboard, Platform, WindowAdapter, WindowEvent,
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        };
        struct Backend(Rc<MinimalSoftwareWindow>, RefCell<String>);
        impl Platform for Backend {
            fn clipboard_text(&self, _: Clipboard) -> Option<String> {
                Some(self.1.borrow().clone())
            }
            fn set_clipboard_text(&self, text: &str, _: Clipboard) {
                self.1.replace(text.to_owned());
            }

            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Backend(window.clone(), RefCell::default())))?;
        let ui = AppWindow::new()?;
        ui.show()?;
        let theme = ui.global::<crate::ui::Theme>();
        let min = (theme.get_min_width(), theme.get_min_height());
        let default = (theme.get_window_width(), theme.get_window_height());
        ui.set_can_check(true);
        ui.set_video_mode(true);
        ui.set_format_index(2);
        let title: slint::SharedString = "Очень длинное название ролика ".repeat(12).into();
        let rows = Rc::new(VecModel::from(vec![
            QueueRow {
                title: title.clone(),
                status: "Несовместимый контейнер".into(),
                media: "YouTube · До 1080p · WebM · 04:32".into(),
                failed: true,
            },
            QueueRow {
                title: "Short title".into(),
                media: "Vimeo · MP4".into(),
                status: "Готово".into(),
                failed: false,
            },
        ]));
        for n in 3..=8 {
            rows.push(QueueRow {
                title: format!("Item {n}").into(),
                status: "В очереди".into(),
                media: "MP4".into(),
                failed: false,
            });
        }
        ui.set_rows(rows.into());
        ui.set_selected_title(title.clone());
        ui.set_current_title(title);
        ui.set_selected_video(true);
        ui.set_queue_caption("Скачано 1200".into());
        ui.set_error_count(12);
        ui.set_full_stats(
            "Скачано 1200 · Уже есть 22 · Ошибок 12 · Пропущено 15 · Отменено 2 · Без обложки 12"
                .into(),
        );
        ui.on_translate(|v| crate::language::english(&v).into());
        ui.set_selected_row(0);
        for english in [false, true] {
            ui.set_english(english);
            for state in [
                "video", "busy", "format", "restore", "playlist", "partial", "audio",
            ] {
                let error = matches!(state, "format" | "restore");
                ui.set_video_mode(state != "audio");
                ui.set_busy(matches!(state, "busy" | "playlist" | "partial"));
                ui.set_summary(
                    if error {
                        "Завершено с ошибками"
                    } else if ui.get_busy() {
                        "Скачивание"
                    } else {
                        "Очередь завершена"
                    }
                    .into(),
                );
                ui.set_stoppable(ui.get_busy());
                ui.set_task_progress(if ui.get_busy() { 0.58 } else { 0. });
                ui.set_selected_details(if error { "Ошибка" } else { "" }.into());
                ui.set_has_errors(error);
                ui.set_can_skip(error);
                ui.set_can_format(state == "format");
                ui.set_can_retry(state == "restore");
                ui.set_can_restore(state == "restore");
                ui.set_partial_list(state == "partial");
                ui.set_can_download_video(matches!(state, "playlist" | "partial"));
                ui.set_prompt(
                    if state == "partial" {
                        "Неполный плейлист · доступно: 37"
                    } else if state == "playlist" {
                        "Найден плейлист · элементов 1200"
                    } else {
                        ""
                    }
                    .into(),
                );
                for scale_factor in [1., 1.25, 1.5, 2.] {
                    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
                    for (w, h) in [min, default] {
                        window.set_size(slint::LogicalSize::new(w, h));
                        let pixels = window.take_snapshot()?;
                        let rows = ui.get_visible_rows();
                        let expected = if (w, h) == min { 3..=3 } else { 4..=5 };
                        assert!(
                            expected.contains(&rows),
                            "{state}, english={english}, {w}x{h} @ {scale_factor}: {rows} rows"
                        );
                        assert_eq!(pixels.width(), (w * scale_factor) as u32);
                        assert_eq!(pixels.height(), (h * scale_factor) as u32);
                        if (scale_factor == 1.
                            || (scale_factor == 2. && state == "playlist" && (w, h) == min))
                            && let Some(output) = std::env::var_os("YT_LAYOUT_SNAPSHOTS")
                        {
                            std::fs::write(
                                PathBuf::from(output)
                                    .join(format!("{state}-{english}-{}.rgba", pixels.width())),
                                pixels.as_bytes(),
                            )?;
                        }
                    }
                }
            }
        }
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1. });
        window.set_size(slint::LogicalSize::new(default.0, default.1));
        ui.set_english(false);
        ui.set_audio_folder(r"D:\Музыка".into());
        ui.set_video_folder(r"D:\Видео".into());
        ui.set_version(env!("CARGO_PKG_VERSION").into());
        window.take_snapshot()?;
        let click = |x, y| {
            let position = slint::LogicalPosition::new(x, y);
            let button = slint::platform::PointerEventButton::Left;
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        click(230., 68.);
        let edit = |code| {
            assert!(ui.invoke_edit_links(edit_shortcut(PhysicalKey::Code(code)).unwrap().into()))
        };
        let link = "https://example.org/";
        ui.set_links(link.into());
        edit(KeyCode::KeyA);
        edit(KeyCode::KeyX);
        assert!(ui.get_links().is_empty());
        edit(KeyCode::KeyV);
        assert_eq!(ui.get_links(), link);
        edit(KeyCode::KeyZ);
        assert!(ui.get_links().is_empty());
        edit(KeyCode::KeyY);
        assert_eq!(ui.get_links(), link);
        ui.set_links("copy".into());
        edit(KeyCode::KeyA);
        edit(KeyCode::KeyC);
        ui.set_links("".into());
        edit(KeyCode::KeyV);
        assert_eq!(ui.get_links(), "copy");
        ui.set_links(link.into());
        let picked = Rc::new(RefCell::new(Vec::new()));
        let log = picked.clone();
        ui.on_choose_folder(move |video| log.borrow_mut().push(video));
        for y in [84., 150.] {
            for (x, y) in [(40., 16.), (50., 82.), (440., y)] {
                click(x, y);
                window.take_snapshot()?;
            }
        }
        assert_eq!(*picked.borrow(), [false, true]);
        if let Some(output) = std::env::var_os("YT_LAYOUT_SNAPSHOTS") {
            for (name, x, y) in [
                ("settings", 40., 16.),
                ("folders", 50., 82.),
                ("close", 600., 300.),
                ("about", 265., 16.),
            ] {
                click(x, y);
                let pixels = window.take_snapshot()?;
                std::fs::write(
                    PathBuf::from(&output).join(format!("{name}.rgba")),
                    pixels.as_bytes(),
                )?;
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
