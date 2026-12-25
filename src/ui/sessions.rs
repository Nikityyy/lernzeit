//! The session list, a week at a time, and the page to change, add or delete a session.

use super::geom::{v2, Rect, V2};
use super::kit::{id, regular, semibold, Align, Column, Key, Ui};
use super::theme::{self, color, label_centered, ButtonLook, SPACING};
use super::{range_names, App, Page, Range};
use crate::edit::Span;
use crate::stats::{self, hours_minutes, Session};
use crate::store::Ms;
use chrono::{Duration, NaiveDate, Timelike};

/// A session being changed, or a new one.
pub struct Editor {
    old: Option<Session>,
    day: NaiveDate,
    /// Hour and minute of the start, then of the end.
    fields: [u32; 4],
    /// The field that the keys change.
    chosen: usize,
    /// The first digit of the field was just typed, and the second may follow.
    typing: bool,
    /// Delete was clicked once and asks again.
    sure: bool,
}

impl Editor {
    fn new(old: Option<Session>, day: NaiveDate, start: Ms, end: Ms) -> Self {
        let (start, end) = (stats::local(start), stats::local(end));
        let fields = [start.hour(), start.minute(), end.hour(), end.minute()];
        Self { old, day, fields, chosen: 0, typing: false, sure: false }
    }

    /// The session as chosen, or why it cannot be saved. An end that was not touched keeps
    /// its seconds.
    fn span(&self, now: Ms) -> Result<Span, &'static str> {
        let [h0, m0, h1, m1] = self.fields;
        let wrong = "Das Ende muss nach dem Beginn liegen.";
        let (start, end) = stats::session_times(self.day, (h0, m0), (h1, m1)).ok_or(wrong)?;
        let kept = |old: Option<Ms>, new: Ms| old.filter(|&old| stats::time(old) == stats::time(new)).unwrap_or(new);
        let (start, end) = (kept(self.old.map(|s| s.start), start), kept(self.old.map(|s| s.end), end));
        if end <= start {
            Err(wrong)
        } else if end > now {
            Err("Das Ende liegt in der Zukunft.")
        } else {
            Ok((start, end))
        }
    }

    fn change(&mut self, field: usize, by: i32) {
        let most = if field.is_multiple_of(2) { 24 } else { 60 };
        self.fields[field] = (self.fields[field] as i32 + by).rem_euclid(most) as u32;
        self.typing = false;
    }

    fn keys(&mut self, keys: &[Key]) {
        for key in keys {
            match *key {
                Key::Up => self.change(self.chosen, 1),
                Key::Down => self.change(self.chosen, -1),
                Key::Right | Key::Tab => self.choose((self.chosen + 1) % 4),
                Key::Left => self.choose((self.chosen + 3) % 4),
                Key::Digit(digit) => {
                    let (hour, before) = (self.chosen.is_multiple_of(2), self.fields[self.chosen]);
                    let both = before * 10 + digit;
                    let done = self.typing || digit > if hour { 2 } else { 5 };
                    self.fields[self.chosen] = if self.typing && both < if hour { 24 } else { 60 } { both } else { digit };
                    if done && self.chosen < 3 {
                        self.choose(self.chosen + 1);
                    } else {
                        self.typing = !done;
                    }
                }
                Key::Enter | Key::Escape => {}
            }
        }
    }

    fn choose(&mut self, field: usize) {
        self.chosen = field;
        self.typing = false;
    }

    pub fn title(&self) -> &'static str {
        if self.old.is_some() { "Sitzung bearbeiten" } else { "Neue Sitzung" }
    }
}

impl App {
    pub fn sessions_page(&mut self, ui: &mut Ui, area: Rect, now: Ms) {
        let today = stats::study_day(now);
        let from = stats::monday(today) - Duration::weeks(self.sessions_back.into());
        let to = from + Duration::days(7);
        let (days, earlier) = {
            let core = self.core.lock().unwrap();
            let open = core.running_since().map(|since| (since, now));
            let start = stats::day_start(from);
            (stats::sessions(&core.store.study, open, from, to), core.store.study.first().is_some_and(|s| s.start < start))
        };
        let mut col = Column::new(area.left(), area.top(), area.width(), SPACING);
        let (name, dates) = range_names(Range::Week, from, to, self.sessions_back);
        let step = theme::stepper(ui, col.next(32.0), "sessions", &name, (earlier, self.sessions_back > 0), true);
        self.sessions_back = self.sessions_back.saturating_add_signed(-step);
        label_centered(ui, &mut col, &dates, regular(13.0), color::SECONDARY);
        col.space(9.0);

        let scroll = Rect::from_min_max(v2(area.left(), col.y), area.max);
        ui.scroll(id("sessions"), scroll, |ui, top| {
            let mut col = Column::new(scroll.left(), top, scroll.width(), SPACING);
            theme::list(ui, &mut col, |ui, list| {
                let (rect, response) = theme::row(ui, list, "add session", 0, 1, true);
                ui.text(rect.left_center(), Align::LEFT_CENTER, "Sitzung hinzufügen", regular(15.0), color::ACCENT);
                let c = rect.right_center() - v2(7.0, 0.0);
                ui.line(c - v2(6.5, 0.0), c + v2(6.5, 0.0), 2.0, color::ACCENT);
                ui.line(c - v2(0.0, 6.5), c + v2(0.0, 6.5), 2.0, color::ACCENT);
                if response.clicked {
                    // The last hour, or an afternoon hour on a day gone by.
                    let day = today.min(to - Duration::days(1));
                    let (start, end) = match day == today {
                        true => ((now - 3_600_000).max(stats::day_start(day)), now),
                        false => (stats::time_on(day, 14, 0), stats::time_on(day, 15, 0)),
                    };
                    self.edit(Editor::new(None, day, start, end));
                }
            });
            if days.is_empty() {
                col.space(24.0);
                label_centered(ui, &mut col, "Keine Sitzungen in dieser Woche.", regular(15.0), color::SECONDARY);
            }
            for (day, sessions) in &days {
                let total = sessions.iter().map(|s| s.studied).sum();
                theme::section_with(ui, &mut col, &stats::day_name(*day, today).to_uppercase(), &hours_minutes(total));
                theme::list(ui, &mut col, |ui, list| {
                    for (i, session) in sessions.iter().enumerate() {
                        let (rect, response) = theme::row(ui, list, ("session", session.start), i, sessions.len(), !session.open);
                        let end = if session.open { "jetzt".to_owned() } else { stats::time(session.end) };
                        let times = format!("{} – {end}", stats::time(session.start));
                        ui.text(rect.left_center(), Align::LEFT_CENTER, &times, regular(15.0), color::LABEL);
                        let (studied, ink) = (hours_minutes(session.studied), if session.open { color::ACCENT } else { color::SECONDARY });
                        // The running session is changed on the timer page.
                        let right = rect.right_center() - v2(if session.open { 0.0 } else { 18.0 }, 0.0);
                        ui.text(right, Align::RIGHT_CENTER, &studied, regular(15.0), ink);
                        if session.open {
                            ui.tooltip(&response, "Läuft gerade");
                            continue;
                        }
                        theme::chevron(ui, rect.right_center());
                        if response.clicked {
                            self.edit(Editor::new(Some(*session), *day, session.start, session.end));
                        }
                    }
                });
            }
            col.space(16.0);
            col.y
        });
    }

    fn edit(&mut self, editor: Editor) {
        self.editor = Some(editor);
        self.page = Page::Editor;
    }

    pub fn editor_page(&mut self, ui: &mut Ui, area: Rect, now: Ms) {
        let Some(mut editor) = self.editor.take() else {
            self.page = Page::Sessions;
            return;
        };
        editor.keys(&ui.input.keys);
        let today = stats::study_day(now);
        let mut col = Column::new(area.left(), area.top(), area.width(), SPACING);
        let day = stats::day_name(editor.day, today);
        if editor.old.is_some() {
            let row = col.next(32.0);
            ui.text(row.center(), Align::CENTER_CENTER, &day, semibold(15.0), color::LABEL);
        } else {
            // The arrow keys move between the fields here.
            let step = theme::stepper(ui, col.next(32.0), "day", &day, (true, editor.day < today), false);
            editor.day += Duration::days(step.into());
        }
        col.space(12.0);

        theme::card(ui, &mut col, |ui, inner| {
            let row = inner.next(20.0);
            let half = row.width() / 2.0;
            let centers = [row.left() + half / 2.0, row.right() - half / 2.0];
            for (x, text) in centers.into_iter().zip(["Beginn", "Ende"]) {
                ui.text(v2(x, row.center().y), Align::CENTER_CENTER, text, regular(13.0), color::SECONDARY);
            }
            let row = inner.next(108.0);
            let width = ((half - 28.0) / 2.0).min(60.0);
            for field in 0..4 {
                let side = if field % 2 == 0 { -1.0 } else { 1.0 };
                let center = V2 { x: centers[field / 2] + side * (width / 2.0 + 6.0), y: row.center().y };
                let step = if field % 2 == 0 { 1 } else { 5 };
                let rect = Rect::from_center_size(center, v2(width, row.height()));
                let (by, clicked) = theme::digits(ui, rect, field, editor.fields[field], step, editor.chosen == field);
                if clicked {
                    editor.choose(field);
                    editor.change(field, by);
                }
            }
            for x in centers {
                ui.text(v2(x, row.center().y - 2.0), Align::CENTER_CENTER, ":", regular(24.0), color::SECONDARY);
            }
            inner.space(6.0);
            let span = editor.span(now);
            let (text, ink) = match span {
                Err(problem) => (problem.to_owned(), color::ACCENT),
                Ok((start, end)) => (hours_minutes(end - start), color::LABEL),
            };
            label_centered(ui, inner, &text, semibold(15.0), ink);
            // Past midnight the date is another than that of the study day.
            if let Ok((start, end)) = span {
                let (from, to) = (stats::local(start).date_naive(), stats::local(end).date_naive());
                if from != editor.day {
                    label_centered(ui, inner, &format!("in der Nacht zum {}", stats::date(from)), regular(13.0), color::SECONDARY);
                } else if to != editor.day {
                    label_centered(ui, inner, &format!("bis zum {}", stats::date(to)), regular(13.0), color::SECONDARY);
                }
            }
            let pause = editor.old.map_or(0, |s| s.end - s.start - s.studied);
            if pause >= 60_000 {
                label_centered(ui, inner, &format!("mit {} Pause", hours_minutes(pause)), regular(13.0), color::SECONDARY);
            }
        });
        col.space(13.0);

        let new = editor.span(now).ok();
        let mut done = ui.key(Key::Escape);
        if theme::button(ui, col.next(44.0), "Speichern", ButtonLook::Accent, new.is_some()) || (new.is_some() && ui.key(Key::Enter)) {
            self.core.lock().unwrap().edit_session(editor.old.map(|s| (s.start, s.end)), new, now);
            // Show the week it is in.
            let week = stats::monday(editor.day);
            self.sessions_back = (stats::monday(today) - week).num_weeks().max(0) as u32;
            done = true;
        }
        if let Some(old) = editor.old {
            col.space(7.0);
            let text = if editor.sure { "Wirklich löschen?" } else { "Sitzung löschen" };
            if theme::button(ui, col.next(44.0), text, ButtonLook::Delete, true) {
                if editor.sure {
                    self.core.lock().unwrap().edit_session(Some((old.start, old.end)), None, now);
                    done = true;
                }
                editor.sure = true;
            }
        }
        if done {
            self.page = Page::Sessions;
        } else {
            self.editor = Some(editor);
        }
    }
}
