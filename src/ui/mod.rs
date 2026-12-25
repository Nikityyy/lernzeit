//! The window's contents: the timer, the statistics and the settings.

pub mod geom;
pub mod kit;
mod sessions;
mod theme;

use crate::core::{Command, Core, PausedBy, Run};
use crate::export;
use crate::spotify::{now, Remote};
use crate::stats::{self, clock, hours_minutes, Entry};
use crate::store::{Ms, SpaceMode, SyncState};
use crate::update::{self, Status, Updater};
use crate::win::gfx::Image;
use crate::win::taskbar::TaskbarTimer;
use crate::win::tray::{self, Tray};
use crate::win::window::{self, Waker};
use crate::win::{autostart, image};
use chrono::{Datelike, Duration, NaiveDate};
use geom::{v2, Color, Rect};
use kit::{id, light, regular, semibold, Align, Column, Key, Ui};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use theme::{color, label, label_centered, ButtonLook, UpdateLook, ROW_MIN, SPACING, SPACING_X};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{OpenEventW, SetEvent, WaitForSingleObject, INFINITE, SYNCHRONIZATION_SYNCHRONIZE};

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Timer,
    Stats,
    Settings,
    Sessions,
    Editor,
}

#[derive(Clone, Copy, PartialEq)]
enum Range {
    Week,
    Month,
    Year,
    /// Everything since the first day studied.
    All,
}

const RANGES: [Range; 4] = [Range::Week, Range::Month, Range::Year, Range::All];

pub struct App {
    core: Arc<Mutex<Core>>,
    remote: Remote,
    page: Page,
    back_to: Page,
    range: Range,
    /// How many weeks, months or years before the current one the statistics show.
    back: u32,
    /// How many weeks before the current one the session list shows.
    sessions_back: u32,
    editor: Option<sessions::Editor>,
    covers: HashMap<String, Rc<Image>>,
    quitting: Arc<AtomicBool>,
    tray: Tray,
    taskbar_timer: TaskbarTimer,
    tooltip: String,
    /// Heights of the timer and of the cards under it, measured in the previous frame.
    timer_height: f32,
    bottom_height: f32,
    restore_event: HANDLE,
    restore_listener: Option<std::thread::JoinHandle<()>>,
    /// Asks the sync thread to read the other devices now.
    sync_wake: std::sync::mpsc::Sender<()>,
    updater: Updater,
    install: Install,
    /// The change to today's time being chosen, not made yet.
    adjust: Option<Ms>,
    /// When the check mark for "up to date" turns back into the arrow.
    current_until: Option<f64>,
    /// The last CSV export could not be written.
    export_failed: bool,
    waker: Waker,
}

/// Installing an update holds up the window for a moment, so it starts only once the
/// button has been drawn busy.
#[derive(Clone, Copy, PartialEq)]
enum Install {
    No,
    Asked,
    Drawn,
}

impl App {
    pub fn new(waker: &Waker, core: Arc<Mutex<Core>>, restore_event: HANDLE, handover: Option<update::Handover>) -> Self {
        let repaint = waker.clone();
        let remote = crate::spotify::start(core.clone(), move || repaint.repaint());
        let quitting = Arc::new(AtomicBool::new(false));
        let tray = {
            let (waker, core, remote, quitting) = (waker.clone(), core.clone(), remote.clone(), quitting.clone());
            Tray::new(move |action| match action {
                tray::Action::Open => waker.command(window::Command::Show),
                tray::Action::Toggle => {
                    if let Some(command) = core.lock().unwrap().toggle(now()) {
                        remote.send(command);
                    }
                    waker.repaint();
                }
                tray::Action::Quit => {
                    quitting.store(true, Ordering::Relaxed);
                    waker.command(window::Command::Close);
                }
            })
        };
        let restore_waker = waker.clone();
        let restore_quitting = quitting.clone();
        let restore_listener = std::thread::spawn(move || {
            let Ok(event) = (unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &crate::restore_event_name()) }) else {
                return;
            };
            loop {
                if unsafe { WaitForSingleObject(event, INFINITE) } != WAIT_OBJECT_0 {
                    break;
                }
                if restore_quitting.load(Ordering::Relaxed) {
                    break;
                }
                restore_waker.command(window::Command::Show);
            }
            unsafe { let _ = CloseHandle(event); }
        });
        let (sync_wake, wake) = std::sync::mpsc::channel();
        let (sync_core, sync_waker) = (core.clone(), waker.clone());
        std::thread::spawn(move || crate::sync::watch(wake, sync_core, move || sync_waker.repaint()));
        let (update_core, update_waker) = (core.clone(), waker.clone());
        let updater = Updater::start(
            move || !update_core.lock().unwrap().store.settings.auto_update_off,
            move || update_waker.repaint(),
        );
        if handover.and_then(|h| h.window).is_some_and(|w| w.minimized) {
            waker.command(window::Command::Minimize);
        }
        let (page, range) = handover.map_or((0, 0), |h| (h.page, h.range));
        Self {
            core,
            remote,
            page: [Page::Timer, Page::Stats, Page::Settings, Page::Sessions].get(page as usize).copied().unwrap_or(Page::Timer),
            back_to: Page::Timer,
            range: RANGES.get(range as usize).copied().unwrap_or(Range::Week),
            back: 0,
            sessions_back: 0,
            editor: None,
            covers: HashMap::new(),
            quitting,
            tray,
            taskbar_timer: TaskbarTimer::new(waker.clone()),
            tooltip: String::new(),
            timer_height: 230.0,
            bottom_height: 220.0,
            restore_event,
            restore_listener: Some(restore_listener),
            sync_wake,
            updater,
            install: Install::No,
            adjust: None,
            current_until: None,
            export_failed: false,
            waker: waker.clone(),
        }
    }

    /// Installs the update, handing the running timer to the new version.
    fn install_update(&mut self, now: Ms) {
        self.install = Install::No;
        let Some(staged) = self.updater.install() else { return };
        let window = update::own_window();
        // Holding the lock keeps the Spotify and sync threads from writing anything
        // after the state is handed over.
        let mut core = self.core.lock().unwrap();
        let handover = update::Handover {
            core: core.hand_over(now),
            window: update::window_state(window),
            // A session being changed is left as it was.
            page: if self.page == Page::Editor { Page::Sessions } else { self.page } as u8,
            range: self.range as u8,
        };
        match update::hand_over(&staged, &handover, core.store.dir()) {
            Ok(()) => {
                self.tray.remove();
                self.taskbar_timer.close();
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("update: {e}");
                core.keep_running(now);
                self.updater.install_failed(&staged);
            }
        }
        drop(core);
        self.waker.repaint();
    }

    /// Asks for a redraw when what the window shows next changes on its own.
    fn schedule_redraw(&self, running: bool, unfinished: bool, today: Ms, music_expected_until: Option<Ms>, now: Ms) {
        if running || unfinished {
            // The core saves the running stretch, or what it could not save before, and expects to be called this often.
            self.waker.tick_after(std::time::Duration::from_secs(30));
        }
        let wait = if running {
            // The timer page shows the seconds tick by, the others only minutes.
            let step = if self.page == Page::Timer { 1000 } else { 60_000 };
            step - today.rem_euclid(step)
        } else {
            // Today's time starts over at 04:00.
            stats::day_start(stats::study_day(now) + Duration::days(1)) - now
        };
        self.waker.repaint_after(std::time::Duration::from_millis(wait.max(0) as u64 + 5));
        // The music button shows the state asked for until Spotify confirms it or that
        // stops counting as on its way.
        if let Some(until) = music_expected_until.filter(|&until| until >= now) {
            self.waker.repaint_after(std::time::Duration::from_millis((until - now) as u64 + 5));
        }
    }

    fn send(&self, command: Option<Command>) {
        if let Some(command) = command {
            self.remote.send(command);
        }
    }

    /// The cover art for an artist or show and album, once Spotify has delivered it.
    fn cover(&mut self, author: &str, album: &str) -> Option<(u64, Rc<Image>)> {
        let key = crate::core::cover_key(author, album);
        if let Some(image) = self.covers.get(&key) {
            return Some((id(&key), image.clone()));
        }
        let path = self.core.lock().unwrap().store.cover_path(&key);
        // Twice the largest size shown, for sharp covers on high-DPI displays.
        let image = Rc::new(image::decode(&std::fs::read(path).ok()?, 128)?);
        self.covers.insert(key.clone(), image.clone());
        Some((id(&key), image))
    }
}

impl crate::win::window::App for App {
    fn logic(&mut self) {
        let now = now();
        let (run, today, unfinished, music_expected_until, show_taskbar_timer, offset) = {
            let mut core = self.core.lock().unwrap();
            core.tick(now);
            if let Some(offset) = self.taskbar_timer.moved_offset() {
                core.store.settings.taskbar_timer_offset = offset;
                core.store.save_settings();
            }
            let settings = &core.store.settings;
            (core.run, core.today(now), core.store.unfinished(), core.music_expected_until(), !settings.hide_taskbar_timer, settings.taskbar_timer_offset)
        };
        self.taskbar_timer.update(show_taskbar_timer, offset, run, today, now);
        let running = matches!(run, Run::Running { .. });
        self.schedule_redraw(running, unfinished, today, music_expected_until, now);
        let tooltip = if running { format!("Lernzeit · {}", clock(today)) } else { "Lernzeit".to_owned() };
        if tooltip != self.tooltip {
            self.tray.set_tooltip(&tooltip);
            self.tooltip = tooltip;
        }
        if self.install == Install::Drawn {
            self.install_update(now);
        }
    }

    fn ui(&mut self, ui: &mut Ui, screen: Rect) {
        let now = now();
        if !matches!(self.page, Page::Settings | Page::Editor) && ui.input.space {
            let mut core = self.core.lock().unwrap();
            let settings = &core.store.settings;
            let mode = if ui.input.shift { settings.shift_space } else { settings.space };
            let command = core.toggle_as(mode, now);
            drop(core);
            self.send(command);
        }
        ui.rect(screen, 0.0, color::BACKGROUND);
        // 16 points of margin at the sides, 12 at the top and bottom.
        let mut col = Column::new(screen.left() + 16.0, screen.top() + 12.0, screen.width() - 32.0, SPACING);
        let bottom = screen.bottom() - 12.0;
        self.top_bar(ui, col.next(32.0));
        col.space(12.0);
        let area = Rect::from_min_max(v2(col.left(), col.y), v2(col.right(), bottom));
        match self.page {
            Page::Timer => self.timer_page(ui, area, now),
            Page::Stats => self.stats_page(ui, area, now),
            Page::Sessions => self.sessions_page(ui, area, now),
            Page::Editor => self.editor_page(ui, area, now),
            Page::Settings => ui.scroll(id("settings"), area, |ui, top| {
                let mut col = Column::new(area.left(), top, area.width(), SPACING);
                self.settings_page(ui, &mut col);
                col.y
            }),
        }
    }

    /// Closing the window keeps Lernzeit running in the tray; the tray menu quits.
    fn close_requested(&mut self) -> bool {
        self.quitting.load(Ordering::Relaxed)
    }

    fn suspend(&mut self) {
        self.core.lock().unwrap().sleep(now());
        self.waker.repaint();
    }

    fn exit(&mut self) {
        self.quitting.store(true, Ordering::Relaxed);
        unsafe { let _ = SetEvent(self.restore_event); }
        if let Some(listener) = self.restore_listener.take() {
            let _ = listener.join();
        }
        self.core.lock().unwrap().shutdown(now());
    }
}

impl App {
    fn top_bar(&mut self, ui: &mut Ui, rect: Rect) {
        let title = match (self.page, &self.editor) {
            (Page::Settings, _) => Some(("Einstellungen", self.back_to)),
            (Page::Editor, Some(editor)) => Some((editor.title(), Page::Sessions)),
            _ => None,
        };
        if let Some((title, back_to)) = title {
            if theme::back_button(ui, rect).clicked || (self.page == Page::Settings && ui.key(Key::Escape)) {
                self.page = back_to;
            }
            ui.text(rect.center(), Align::CENTER_CENTER, title, semibold(15.0), color::LABEL);
            return;
        }
        let middle = Rect::from_center_size(rect.center(), v2(240.0, 32.0));
        const TABS: [Page; 3] = [Page::Timer, Page::Stats, Page::Sessions];
        let current = TABS.iter().position(|&page| page == self.page).unwrap_or(0);
        self.page = TABS[theme::segmented(ui, middle, &["Timer", "Statistik", "Sitzungen"], current)];
        if self.updater.enabled() {
            self.update_button(ui, Rect::from_min_size(rect.min, v2(32.0, rect.height())));
        }
        let gear = Rect::from_min_max(v2(rect.right() - 32.0, rect.top()), rect.max);
        let response = theme::gear_button(ui, gear);
        ui.tooltip(&response, "Einstellungen");
        if response.clicked {
            self.back_to = self.page;
            self.page = Page::Settings;
        }
    }

    /// Looks for updates, and installs one that was found.
    fn update_button(&mut self, ui: &mut Ui, rect: Rect) {
        self.updater.in_view();
        let status = self.updater.status();
        // "Up to date" shows for a moment, then the button offers to look again.
        let recent = if status == Status::Current {
            let until = *self.current_until.get_or_insert(ui.now() + 4.0);
            if ui.now() < until {
                ui.repaint_in(until - ui.now());
            }
            ui.now() < until
        } else {
            self.current_until = None;
            false
        };
        let (look, tip) = match &status {
            _ if self.install != Install::No => (UpdateLook::Busy, "Wird aktualisiert …".to_owned()),
            Status::Installing => (UpdateLook::Busy, "Wird aktualisiert …".to_owned()),
            Status::Checking => (UpdateLook::Busy, "Sucht nach Updates …".to_owned()),
            Status::Ready(staged) => (UpdateLook::Install, format!("Auf {} aktualisieren", staged.version)),
            Status::Current if recent => (UpdateLook::Done, format!("Lernzeit {} ist aktuell", update::VERSION)),
            Status::Idle | Status::Current => (UpdateLook::Look, "Nach Updates suchen".to_owned()),
            Status::CheckFailed => (UpdateLook::Retry, "Suche fehlgeschlagen. Nochmal versuchen".to_owned()),
            Status::InstallFailed => (UpdateLook::Retry, "Update fehlgeschlagen. Nochmal versuchen".to_owned()),
        };
        let response = theme::update_button(ui, rect, look);
        ui.tooltip(&response, tip);
        if self.install == Install::Asked {
            self.install = Install::Drawn;
            ui.repaint_in(0.0);
        }
        if response.clicked {
            match look {
                UpdateLook::Install => self.install = Install::Asked,
                UpdateLook::Look | UpdateLook::Retry => self.updater.check_now(),
                UpdateLook::Busy | UpdateLook::Done => {}
            }
        }
    }

    // ---------------------------------------------------------------- Timer

    fn timer_page(&mut self, ui: &mut Ui, full: Rect, now: Ms) {
        let core = self.core.lock().unwrap();
        let run = core.run;
        let today = core.today(now);
        let open = core.running_since().map(|since| (since, now));
        let monday = stats::monday(stats::study_day(now));
        let week = stats::studied(&core.store.study, open, monday, monday + Duration::days(7));
        let (space, shift_space) = (core.store.settings.space, core.store.settings.shift_space);
        let spotify = core.spotify_found;
        let playing = core.music_playing(now);
        let track = core.track.clone();
        let unsaved = core.store.unsaved();
        let most = core.adjustable(now);
        drop(core);

        // The cards sit at the bottom; the timer is centred in the space above them.
        // Both heights are measured in the previous frame.
        let bottom = Rect::from_min_max(v2(full.left(), full.bottom() - self.bottom_height), full.max);
        let top = Rect::from_min_max(full.min, v2(full.right(), bottom.top()));

        let mut timer = Column::new(top.left(), top.top(), top.width(), SPACING);
        timer.space(((top.height() - self.timer_height) / 2.0 - 16.0).max(0.0));
        let timer_top = timer.y;
        let status = match run {
            Run::Stopped => "Bereit",
            Run::Running { .. } => "Läuft",
            Run::Paused { by: PausedBy::You } => "Pausiert",
            Run::Paused { by: PausedBy::Spotify } => "Pausiert · Musik aus",
            Run::Paused { by: PausedBy::Sleep } => "Pausiert · PC hat geschlafen",
        };
        let is_running = matches!(run, Run::Running { .. });
        if let Some(by) = self.adjust {
            self.adjust_panel(ui, &mut timer, by, today, most, now);
        } else {
            label_centered(ui, &mut timer, status, regular(15.0), color::SECONDARY);
            big_clock(ui, &mut timer, &clock(today), is_running);
            timer.space(20.0);
            let tip = if is_running { "Pausieren (Leertaste)" } else { "Starten (Leertaste)" };
            let slot = timer.next(76.0);
            let button = theme::play_button(ui, Rect::from_center_size(slot.center(), v2(76.0, 76.0)), "play", color::ACCENT, color::ACCENT_HOVER, Color::WHITE, is_running);
            ui.tooltip(&button, tip);
            if button.clicked {
                let command = self.core.lock().unwrap().toggle(now);
                self.send(command);
            }
            timer.space(18.0);
            let slot = timer.next(30.0);
            if theme::quiet_button(ui, slot.center(), "Zeit anpassen") {
                self.adjust = Some(0);
            }
        }
        let timer_height = timer.y - timer_top;

        let mut cards = Column::new(bottom.left(), bottom.top(), bottom.width(), SPACING);
        theme::card(ui, &mut cards, |ui, inner| {
            let width = (inner.width - SPACING_X) / 2.0;
            let mut height: f32 = 0.0;
            for (i, (label_text, ms)) in [("Heute", today), ("Diese Woche", week)].into_iter().enumerate() {
                let mut col = Column::new(inner.x + (width + SPACING_X) * i as f32, inner.y, width, SPACING);
                label(ui, &mut col, label_text, regular(13.0), color::SECONDARY);
                label(ui, &mut col, &hours_minutes(ms), semibold(20.0), color::LABEL);
                height = height.max(col.bottom - inner.y);
            }
            inner.next(height);
        });
        cards.space(12.0);
        theme::card(ui, &mut cards, |ui, inner| {
            let cover = Rect::from_min_size(v2(inner.x, inner.y), v2(52.0, 52.0));
            let image = track.as_ref().and_then(|tr| self.cover(tr.author(), &tr.album));
            theme::cover(ui, cover, image);
            let text_x = cover.right() + SPACING_X + 12.0;
            let text_width = inner.right() - text_x - 36.0 - 12.0;
            let (title, sub) = match (&track, spotify) {
                (Some(tr), _) => (tr.title.clone(), tr.author().to_owned()),
                (None, true) => ("Spotify".to_owned(), "Nichts ausgewählt".to_owned()),
                (None, false) => ("Spotify ist nicht geöffnet".to_owned(), "Starte die Spotify-App".to_owned()),
            };
            let mut text = Column::new(text_x, inner.y, text_width, SPACING);
            text.space(7.0);
            let title = theme::fit(ui, &title, semibold(15.0), text_width);
            label(ui, &mut text, &title, semibold(15.0), color::LABEL);
            let sub = theme::fit(ui, &sub, regular(13.0), text_width);
            label(ui, &mut text, &sub, regular(13.0), color::SECONDARY);
            let height = cover.height().max(text.bottom - inner.y).max(ROW_MIN);
            if spotify {
                let rect = Rect::from_min_size(v2(inner.right() - 36.0, inner.y + (height - 36.0) / 2.0), v2(36.0, 36.0));
                let tip = if playing { "Nur Musik pausieren" } else { "Nur Musik abspielen" };
                let button = theme::play_button(ui, rect, "music", color::FILL, color::FILL_HOVER, color::LABEL, playing);
                ui.tooltip(&button, tip);
                if button.clicked {
                    let command = self.core.lock().unwrap().toggle_music(now);
                    self.send(command);
                }
            }
            inner.next(height);
        });
        cards.space(10.0);
        if unsaved {
            // In place of the hints, so nothing moves.
            label_centered(ui, &mut cards, "Speichern nicht möglich. Ist die Festplatte voll?", regular(12.0), color::ACCENT);
            label_centered(ui, &mut cards, "Lernzeit versucht es alle 30 Sekunden erneut.", regular(12.0), color::ACCENT);
        } else {
            for (key, mode) in [("Leertaste", space), ("Umschalt + Leertaste", shift_space)] {
                let hint = format!("{key} pausiert {}", space_mode_text(mode));
                label_centered(ui, &mut cards, &hint, regular(12.0), color::SECONDARY);
            }
        }
        let bottom_height = cards.bottom - bottom.top();

        if (bottom_height - self.bottom_height).abs() > 0.5 || (timer_height - self.timer_height).abs() > 0.5 {
            self.bottom_height = bottom_height;
            self.timer_height = timer_height;
            ui.discard = true;
        }
    }

    /// In place of the button, for when you forgot to start or stop the timer: choose how
    /// many minutes to add or take out. The clock shows what comes out, and nothing changes
    /// until it is confirmed.
    fn adjust_panel(&mut self, ui: &mut Ui, col: &mut Column, by: Ms, today: Ms, (most_out, most_in): (Ms, Ms), now: Ms) {
        const MINUTE: Ms = 60_000;
        let mut by = by;
        let title = match by {
            0 => "Vergessen zu starten oder zu stoppen?".to_owned(),
            _ => stats::change(by),
        };
        let (font, ink) = if by == 0 { (regular(15.0), color::SECONDARY) } else { (semibold(15.0), color::ACCENT) };
        label_centered(ui, col, &title, font, ink);
        big_clock(ui, col, &clock(today + by), by != 0);
        col.space(22.0);

        let row = col.next(40.0);
        let steps = [-15, -5, -1, 1, 5, 15];
        let (gap, wide) = (6.0, 20.0);
        let width = ((row.width() - wide - 4.0 * gap) / 6.0).min(52.0);
        let mut x = row.center().x - (6.0 * width + wide + 4.0 * gap) / 2.0;
        for (i, minutes) in steps.into_iter().enumerate() {
            let rect = Rect::from_min_size(v2(x, row.top()), v2(width, row.height()));
            let left = if minutes < 0 { by > -most_out } else { by < most_in };
            let text = format!("{}{}", if minutes < 0 { "−" } else { "+" }, i32::abs(minutes));
            if theme::button(ui, rect, &text, ButtonLook::Plain, left) {
                by += Ms::from(minutes) * MINUTE;
            }
            x += width + if i == 2 { wide } else { gap };
        }
        if ui.key(Key::Up) {
            by += MINUTE;
        }
        if ui.key(Key::Down) {
            by -= MINUTE;
        }
        // After reaching the most there is, the next step goes by whole minutes again.
        self.adjust = Some(by.clamp(-most_out, most_in));

        col.space(14.0);
        let row = col.next(44.0);
        let half = v2((6.0 * width + wide + 4.0 * gap - 10.0) / 2.0, row.height());
        let cancel = Rect::from_min_size(v2(row.center().x - half.x - 5.0, row.top()), half);
        let apply = Rect::from_min_size(v2(row.center().x + 5.0, row.top()), half);
        if theme::button(ui, cancel, "Abbrechen", ButtonLook::Plain, true) || ui.key(Key::Escape) {
            self.adjust = None;
        }
        if theme::button(ui, apply, "Übernehmen", ButtonLook::Accent, by != 0) || (by != 0 && ui.key(Key::Enter)) {
            self.core.lock().unwrap().adjust(by.clamp(-most_out, most_in), now);
            self.adjust = None;
        }
        // As tall as the button it replaces, so the clock stays where it is.
        col.space(24.0);
    }

    // ---------------------------------------------------------------- Stats

    fn stats_page(&mut self, ui: &mut Ui, area: Rect, now: Ms) {
        let range = self.range;
        let today = stats::study_day(now);
        let (days, first, from, to, hours, top) = {
            let core = self.core.lock().unwrap();
            let open = core.running_since().map(|since| (since, now));
            let days = stats::per_day(&core.store.study, open);
            let first = days.keys().next().copied().unwrap_or(today).min(today);
            let (from, to) = bounds(range, today, first, self.back);
            let hours = stats::per_hour(&core.store.study, open, from, to);
            let top = stats::top(&core.store.listening, core.listening_now(now).as_ref(), from, to, 5);
            (days, first, from, to, hours, top)
        };

        let mut col = Column::new(area.left(), area.top(), area.width(), SPACING);
        let chosen = theme::segmented(ui, col.next(32.0), &["Woche", "Monat", "Jahr", "Gesamt"], range as usize);
        if RANGES[chosen] != range {
            self.range = RANGES[chosen];
            self.back = 0;
        }
        col.space(12.0);
        // The day, month or year of today, if it is in view.
        let current = self.back == 0;
        let (name, dates) = range_names(range, from, to, self.back);
        if range != Range::All {
            let step = theme::stepper(ui, col.next(32.0), "range", &name, (first < from, !current), true);
            self.back = self.back.saturating_add_signed(-step);
            col.space(6.0);
        }
        let scroll = Rect::from_min_max(v2(area.left(), col.y), area.max);

        ui.scroll(id("stats"), scroll, |ui, top_y| {
            let mut col = Column::new(scroll.left(), top_y, scroll.width(), SPACING);
            let total: Ms = days.range(from..to).map(|(_, ms)| ms).sum();
            let counted = stats::counted_days(from, to, first, today);
            let elapsed = (counted.1 - counted.0).num_days();
            theme::card(ui, &mut col, |ui, inner| {
                label(ui, inner, &dates, regular(13.0), color::SECONDARY);
                label(ui, inner, &hours_minutes(total), semibold(28.0), color::LABEL);
                label(ui, inner, &format!("Ø {} pro Tag", hours_minutes(total / elapsed)), regular(13.0), color::SECONDARY);
                // The week view averages the full weeks before this one, from the first
                // week studied in the last year (an old Clock session would otherwise
                // spread the average over years); month and year average their own
                // weeks so far, matching the line above.
                let weekly = match range {
                    Range::Week => days
                        .range(from - Duration::weeks(52)..from)
                        .next()
                        .map(|(&first, _)| stats::per_week(&days, stats::monday(first), from)),
                    Range::Month | Range::Year | Range::All => Some(stats::per_week(&days, counted.0, counted.1)),
                };
                if let Some(weekly) = weekly {
                    label(ui, inner, &format!("Ø {} pro Woche", hours_minutes(weekly)), regular(13.0), color::SECONDARY);
                }
                inner.space(14.0);
                match range {
                    Range::Week => {
                        let this: Vec<Ms> = (0..7).map(|i| days.get(&(from + Duration::days(i))).copied().unwrap_or(0)).collect();
                        let last: Vec<Ms> = (0..7).map(|i| days.get(&(from - Duration::days(7 - i))).copied().unwrap_or(0)).collect();
                        let labels = ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"];
                        let today_index = current.then(|| (today - from).num_days() as usize);
                        bars(ui, inner, "week", &this, Some(&last), &|i| Some(labels[i].to_owned()), today_index);
                        inner.space(8.0);
                        legend(ui, inner, if current { "Diese Woche" } else { "Gezeigte Woche" });
                    }
                    Range::Month => {
                        let n = (to - from).num_days() as usize;
                        let values: Vec<Ms> = (0..n).map(|i| days.get(&(from + Duration::days(i as i64))).copied().unwrap_or(0)).collect();
                        let today_index = current.then(|| (today - from).num_days() as usize);
                        bars(ui, inner, "month", &values, None, &|i| [0, 7, 14, 21, 28].contains(&i).then(|| (i + 1).to_string()), today_index);
                    }
                    Range::Year => {
                        // One bar per month, like the year view in Apple Health.
                        let months: Vec<Ms> = (1..=12)
                            .map(|m| {
                                let start = NaiveDate::from_ymd_opt(from.year(), m, 1).unwrap_or(from);
                                days.range(start..stats::next_month(start)).map(|(_, ms)| ms).sum()
                            })
                            .collect();
                        let initials = ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"];
                        bars(ui, inner, "year", &months, None, &|i| Some(initials[i].to_owned()), current.then(|| today.month0() as usize));
                    }
                    Range::All => {
                        // One bar per month since the first one studied.
                        let mut starts = vec![stats::first_of_month(from)];
                        while let Some(&last) = starts.last().filter(|&&m| m < stats::first_of_month(today)) {
                            starts.push(stats::next_month(last));
                        }
                        let months: Vec<Ms> = starts.iter().map(|&m| days.range(m..stats::next_month(m)).map(|(_, ms)| ms).sum()).collect();
                        let label = |i: usize| -> Option<String> {
                            let month = starts[i];
                            if starts.len() <= 12 {
                                // Within a year's worth, the months as in the year view.
                                return Some(["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"][month.month0() as usize].to_owned());
                            }
                            // Otherwise each year at its January, and the first year where
                            // its label does not run into the next January's.
                            (month.month() == 1 || (i == 0 && month.month() <= 10)).then(|| month.year().to_string())
                        };
                        bars(ui, inner, "all", &months, None, &label, Some(starts.len() - 1));
                    }
                }
            });

            if range == Range::All {
                let studied = days.values().filter(|&&ms| ms > 0).count();
                let best = days.iter().max_by_key(|(_, &ms)| ms).filter(|(_, &ms)| ms > 0);
                theme::section(ui, &mut col, "REKORDE");
                theme::list(ui, &mut col, |ui, list| {
                    let rows = [
                        ("Lerntage", studied.to_string()),
                        ("Längste Serie", match stats::longest_streak(&days) { 1 => "1 Tag".to_owned(), n => format!("{n} Tage") }),
                        ("Bester Tag", best.map_or("–".to_owned(), |(_, &ms)| hours_minutes(ms))),
                        ("Erster Lerntag", if studied > 0 { stats::date(from) } else { "–".to_owned() }),
                    ];
                    for (i, (name, value)) in rows.iter().enumerate() {
                        let (rect, response) = theme::row(ui, list, ("record", i), i, rows.len(), false);
                        ui.text(rect.left_center(), Align::LEFT_CENTER, name, regular(15.0), color::LABEL);
                        ui.text(rect.right_center(), Align::RIGHT_CENTER, value, regular(15.0), color::SECONDARY);
                        if let (2, Some((&day, _))) = (i, best) {
                            ui.tooltip(&response, stats::date(day));
                        }
                    }
                });
            }

            theme::section(ui, &mut col, "TAGESZEIT");
            theme::card(ui, &mut col, |ui, inner| {
                let total: Ms = hours.iter().sum();
                if total == 0 {
                    label(ui, inner, "Noch keine Lernzeit in diesem Zeitraum.", regular(15.0), color::SECONDARY);
                } else {
                    let peak = (0..24).max_by_key(|&h| hours[h] + hours[(h + 1) % 24]).unwrap_or(0);
                    label(ui, inner, &format!("Am meisten zwischen {} und {} Uhr", peak, (peak + 2) % 24), regular(15.0), color::LABEL);
                    inner.space(12.0);
                    bars(ui, inner, "hours", &hours, None, &|i| (i % 6 == 0).then(|| format!("{i}")), None);
                }
            });

            for (title, entries, empty_text) in [
                ("SONGS", &top.songs, "Noch keine Songs beim Lernen."),
                ("KÜNSTLER", &top.artists, "Noch keine Künstler beim Lernen."),
                ("PODCASTS", &top.podcasts, "Noch keine Podcasts beim Lernen."),
            ] {
                theme::section(ui, &mut col, title);
                theme::card(ui, &mut col, |ui, inner| {
                    if entries.is_empty() {
                        label(ui, inner, empty_text, regular(15.0), color::SECONDARY);
                    }
                    for (i, entry) in entries.iter().enumerate() {
                        if i > 0 {
                            inner.space(8.0);
                            theme::separator(ui, inner, 52.0);
                            inner.space(8.0);
                        }
                        self.entry_row(ui, inner, entry);
                    }
                });
            }
            col.space(16.0);
            col.y
        });
    }

    fn entry_row(&mut self, ui: &mut Ui, col: &mut Column, entry: &Entry) {
        let cover = Rect::from_min_size(v2(col.x, col.y), v2(40.0, 40.0));
        let image = self.cover(&entry.author, &entry.album);
        theme::cover(ui, cover, image);
        let text_x = cover.right() + SPACING_X + 12.0;
        let minutes = hours_minutes(entry.ms);
        let width = col.right() - text_x - ui.text_size(&minutes, regular(13.0)).x - 12.0;
        let mut text = Column::new(text_x, col.y, width, SPACING);
        if entry.subtitle.is_empty() {
            text.space(10.0);
        }
        let title = theme::fit(ui, &entry.title, regular(15.0), width);
        label(ui, &mut text, &title, regular(15.0), color::LABEL);
        if !entry.subtitle.is_empty() {
            let subtitle = theme::fit(ui, &entry.subtitle, regular(13.0), width);
            label(ui, &mut text, &subtitle, regular(13.0), color::SECONDARY);
        }
        let height = cover.height().max(text.bottom - col.y).max(ROW_MIN);
        ui.text(v2(col.right(), col.y + height / 2.0), Align::RIGHT_CENTER, &minutes, regular(13.0), color::SECONDARY);
        col.next(height);
    }

    // ---------------------------------------------------------------- Settings

    fn settings_page(&mut self, ui: &mut Ui, col: &mut Column) {
        let mut core = self.core.lock().unwrap();
        let settings = &mut core.store.settings;
        let changed = space_choice(ui, col, "LEERTASTE PAUSIERT", "space", &mut settings.space)
            | space_choice(ui, col, "UMSCHALT + LEERTASTE PAUSIERT", "shift-space", &mut settings.shift_space);
        if changed {
            core.store.save_settings();
        }
        theme::section(ui, col, "SPOTIFY");
        theme::list(ui, col, |ui, list| {
            let on = core.store.settings.spotify_pauses_timer;
            if settings_switch(ui, list, 0, 1, "Spotify pausiert den Timer", on) {
                core.set_spotify_pauses_timer(!on);
            }
        });
        theme::section(ui, col, "ALLGEMEIN");
        theme::list(ui, col, |ui, list| {
            let show = !core.store.settings.hide_taskbar_timer;
            if settings_switch(ui, list, 0, 3, "Timer in der Taskleiste", show) {
                core.store.settings.hide_taskbar_timer = show;
                core.store.save_settings();
                self.waker.repaint();
            }
            let on = autostart::enabled();
            if settings_switch(ui, list, 1, 3, "Mit Windows starten", on) {
                autostart::set(!on);
            }
            let on = !core.store.settings.auto_update_off;
            if settings_switch(ui, list, 2, 3, "Automatisch nach Updates suchen", on) {
                core.store.settings.auto_update_off = on;
                core.store.save_settings();
            }
        });
        theme::section(ui, col, "SYNCHRONISIERUNG");
        let sync = core.store.sync_state();
        theme::list(ui, col, |ui, list| match sync {
            SyncState::Searching | SyncState::Unavailable => {
                let text = if sync == SyncState::Searching { "OneDrive wird gesucht …" } else { "OneDrive nicht gefunden" };
                let (rect, _) = theme::row(ui, list, "onedrive", 0, 1, false);
                ui.text(rect.left_center(), Align::LEFT_CENTER, text, regular(15.0), color::SECONDARY);
            }
            SyncState::Off | SyncState::On { .. } => {
                let on = matches!(sync, SyncState::On { .. });
                let count = if on { 2 } else { 1 };
                if settings_switch(ui, list, 0, count, "Über OneDrive synchronisieren", on) {
                    core.store.set_sync(!on);
                    let _ = self.sync_wake.send(());
                }
                if let SyncState::On { devices } = sync {
                    let (rect, _) = theme::row(ui, list, "devices", 1, count, false);
                    ui.text(rect.left_center(), Align::LEFT_CENTER, "Geräte", regular(15.0), color::LABEL);
                    ui.text(rect.right_center(), Align::RIGHT_CENTER, &devices.to_string(), regular(15.0), color::SECONDARY);
                }
            }
        });
        let dir = core.store.dir().to_path_buf();
        drop(core);

        theme::section(ui, col, "DATEN");
        theme::list(ui, col, |ui, list| {
            let (rect, response) = theme::row(ui, list, "folder", 0, 2, true);
            ui.text(rect.left_center(), Align::LEFT_CENTER, "Datenordner öffnen", regular(15.0), color::LABEL);
            theme::chevron(ui, rect.right_center());
            if response.clicked {
                let _ = std::process::Command::new("explorer").arg(&dir).spawn();
            }
            let (rect, response) = theme::row(ui, list, "export", 1, 2, true);
            let (text, ink) = if self.export_failed { ("Export fehlgeschlagen. Datei noch geöffnet?", color::ACCENT) } else { ("Als CSV exportieren", color::LABEL) };
            ui.text(rect.left_center(), Align::LEFT_CENTER, text, regular(15.0), ink);
            theme::chevron(ui, rect.right_center());
            if response.clicked {
                let core = self.core.lock().unwrap();
                let written = export::to_downloads(&core.store.study, &core.store.listening);
                drop(core);
                self.export_failed = written.is_err();
                match written {
                    // Explorer opens the Downloads folder with the export selected.
                    Ok(path) => {
                        let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
                    }
                    Err(e) => eprintln!("export: {e}"),
                }
            }
        });
        col.space(24.0);
        label_centered(ui, col, concat!("Lernzeit ", env!("CARGO_PKG_VERSION")), regular(12.0), color::SECONDARY);
    }
}

/// A list of what space can pause, with a check by the one chosen. True when it changed.
fn space_choice(ui: &mut Ui, col: &mut Column, title: &str, key: &str, chosen: &mut SpaceMode) -> bool {
    theme::section(ui, col, title);
    let mut changed = false;
    theme::list(ui, col, |ui, list| {
        let modes = [SpaceMode::Both, SpaceMode::TimerOnly, SpaceMode::MusicOnly];
        for (i, mode) in modes.into_iter().enumerate() {
            let (rect, response) = theme::row(ui, list, (key, i), i, modes.len(), true);
            let text = space_mode_text(mode);
            // "Nur den Timer" as a choice of its own.
            let text = text[..1].to_uppercase() + &text[1..];
            ui.text(rect.left_center(), Align::LEFT_CENTER, &text, regular(15.0), color::LABEL);
            if *chosen == mode {
                theme::check(ui, rect.right_center(), color::ACCENT);
            }
            if response.clicked && *chosen != mode {
                *chosen = mode;
                changed = true;
            }
        }
    });
    changed
}

/// What space pauses, as the end of "Leertaste pausiert …".
fn space_mode_text(mode: SpaceMode) -> &'static str {
    match mode {
        SpaceMode::Both => "Timer und Musik",
        SpaceMode::TimerOnly => "nur den Timer",
        SpaceMode::MusicOnly => "nur die Musik",
    }
}

fn settings_switch(ui: &mut Ui, list: &mut Column, index: usize, count: usize, label: &str, on: bool) -> bool {
    let (rect, _) = theme::row(ui, list, ("row", label), index, count, false);
    ui.text(rect.left_center(), Align::LEFT_CENTER, label, regular(15.0), color::LABEL);
    let knob = Rect::from_min_max(rect.right_center() - v2(51.0, 15.5), rect.right_center() + v2(0.0, 15.5));
    theme::switch(ui, knob, ("switch", label), on).clicked
}

/// The days the range covers, `back` ranges before the current one: `from` inclusive, `to`
/// exclusive. `first` is the first day studied.
fn bounds(range: Range, today: NaiveDate, first: NaiveDate, back: u32) -> (NaiveDate, NaiveDate) {
    match range {
        Range::Week => {
            let monday = stats::monday(today) - Duration::weeks(back.into());
            (monday, monday + Duration::days(7))
        }
        Range::Month => {
            let month = stats::first_of_month(today) - chrono::Months::new(back);
            (month, stats::next_month(month))
        }
        Range::Year => {
            let january = |year| NaiveDate::from_ymd_opt(year, 1, 1).unwrap_or(today);
            let year = today.year() - back as i32;
            (january(year), january(year + 1))
        }
        Range::All => (first, today + Duration::days(1)),
    }
}

/// What the range is called, and its dates.
fn range_names(range: Range, from: NaiveDate, to: NaiveDate, back: u32) -> (String, String) {
    let dates = match range {
        Range::Week | Range::All => stats::date_range(from, to - Duration::days(1)),
        Range::Month => stats::month(from),
        Range::Year => from.year().to_string(),
    };
    let name = match (range, back) {
        (Range::Week, 0) => "Diese Woche",
        (Range::Week, 1) => "Letzte Woche",
        (Range::Month, 0) => "Dieser Monat",
        (Range::Month, 1) => "Letzter Monat",
        (Range::Year, 0) => "Dieses Jahr",
        (Range::Year, 1) => "Letztes Jahr",
        (Range::Week, n) => return (format!("Vor {n} Wochen"), dates),
        (Range::Month, n) => return (format!("Vor {n} Monaten"), dates),
        (Range::Year, n) => return (format!("Vor {n} Jahren"), dates),
        (Range::All, _) => "Insgesamt",
    };
    (name.to_owned(), dates)
}

/// Today's study time in thin, large digits. Every digit gets the same width, so the
/// numbers do not shift as they change.
fn big_clock(ui: &mut Ui, col: &mut Column, text: &str, running: bool) {
    let font = light(68.0);
    let digit = (0..10).map(|d| ui.text_size(&d.to_string(), font).x).fold(0.0, f32::max);
    let colon = ui.text_size(":", font).x;
    let width: f32 = text.chars().map(|c| if c == ':' { colon } else { digit }).sum();
    let slot = col.next(80.0);
    let ink = if running { color::LABEL } else { color::SECONDARY };
    let mut x = slot.center().x - width / 2.0;
    for c in text.chars() {
        let w = if c == ':' { colon } else { digit };
        ui.text(v2(x + w / 2.0, slot.center().y), Align::CENTER_CENTER, c.encode_utf8(&mut [0; 4]), font, ink);
        x += w;
    }
}

/// A bar chart. `ghost` draws faint bars behind, for the week before. `label` names
/// some bars below the chart; `highlight` marks today.
#[allow(clippy::too_many_arguments)]
fn bars(ui: &mut Ui, col: &mut Column, key: &str, values: &[Ms], ghost: Option<&[Ms]>, label: &dyn Fn(usize) -> Option<String>, highlight: Option<usize>) {
    let height = 140.0;
    let rect = col.next(height + 22.0);
    let response = ui.interact(id(("bars", key)), rect);
    let chart = Rect::from_min_size(rect.min, v2(rect.width(), height));
    let max = values.iter().chain(ghost.into_iter().flatten()).copied().max().unwrap_or(0);
    // The scale rounds up to whole hours (or 15 minutes for short charts).
    let step = if max <= 3_600_000 { 900_000 } else { 3_600_000 };
    let top = ((max + step - 1) / step).max(1) * step;
    ui.hline(chart.left(), chart.right(), chart.top(), color::SEPARATOR);
    ui.hline(chart.left(), chart.right(), chart.bottom(), color::SEPARATOR);
    ui.text(v2(chart.right(), chart.top() + 3.0), Align::RIGHT_TOP, &hours_minutes(top), regular(11.0), color::SECONDARY);

    let n = values.len();
    let slot = chart.width() / n as f32;
    let bar_width = (slot * 0.56).clamp(2.0, 28.0);
    let radius = (bar_width / 4.0).min(5.0).floor();
    let bar = |i: usize, ms: Ms| {
        let h = (ms as f32 / top as f32 * (height - 22.0)).max(if ms > 0 { 2.0 } else { 0.0 });
        let x = chart.left() + slot * (i as f32 + 0.5);
        Rect::from_min_max(v2(x - bar_width / 2.0, chart.bottom() - h), v2(x + bar_width / 2.0, chart.bottom()))
    };
    let mut hovered = None;
    for i in 0..n {
        if let Some(ghost) = ghost {
            ui.rect(bar(i, ghost[i]), radius, color::FILL);
        }
        let ink = if highlight.is_some_and(|h| i > h) { color::TERTIARY } else { color::ACCENT };
        ui.rect(bar(i, values[i]), radius, ink);
        let x = chart.left() + slot * (i as f32 + 0.5);
        if let Some(text) = label(i) {
            let strong = highlight == Some(i);
            let font = if strong { semibold(11.0) } else { regular(11.0) };
            ui.text(v2(x, rect.bottom()), Align::CENTER_BOTTOM, &text, font, if strong { color::LABEL } else { color::SECONDARY });
        }
        if let (true, Some(pointer)) = (response.hovered, ui.input.pointer) {
            if (pointer.x - x).abs() <= slot / 2.0 {
                hovered = Some(i);
            }
        }
    }
    if let Some(i) = hovered {
        let mut text = hours_minutes(values[i]);
        if let Some(ghost) = ghost {
            text += &format!("\nVorwoche: {}", hours_minutes(ghost[i]));
        }
        ui.tooltip(&response, text);
    }
}

/// "■ Diese Woche  ■ Vorwoche" under the week chart.
fn legend(ui: &mut Ui, col: &mut Column, shown: &str) {
    // Measured: the row under the chart is 20 points tall.
    let row = col.next(20.0);
    let mut x = row.left();
    for (ink, text) in [(color::ACCENT, shown), (color::FILL, "Vorwoche")] {
        let square = Rect::from_min_size(v2(x, row.center().y - 5.0), v2(10.0, 10.0));
        ui.rect(square, 3.0, ink);
        x = square.right() + SPACING_X;
        let label = ui.text(v2(x, row.center().y), Align::LEFT_CENTER, text, regular(12.0), color::SECONDARY);
        x = label.right() + SPACING_X + 10.0;
    }
}
