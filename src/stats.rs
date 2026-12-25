//! Turns stretches of time into days, hours and top lists.
//!
//! A study day runs from 04:00 to 04:00 local time, so a session from 23:00 to 01:30
//! belongs to the evening it started in.

use crate::edit::{join, Span};
use crate::store::{Kind, Listen, Ms, Study};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, TimeZone, Timelike};
use std::collections::{BTreeMap, HashMap};

const DAY_STARTS_AT: u32 = 4;

pub fn local(ms: Ms) -> DateTime<Local> {
    Local.timestamp_millis_opt(ms).earliest().unwrap_or_else(Local::now)
}

/// The study day `ms` belongs to.
pub fn study_day(ms: Ms) -> NaiveDate {
    // Local time is slow to work out on Windows and this runs for every stretch in
    // the history, so start from the UTC date and correct it with the cached starts.
    let mut day = DateTime::from_timestamp_millis(ms).map_or(NaiveDate::MIN, |t| t.date_naive());
    while day > NaiveDate::MIN && ms < day_start(day) {
        day = day.pred_opt().unwrap_or(day);
    }
    while day < NaiveDate::MAX && ms >= day_start(day.succ_opt().unwrap_or(day)) {
        day = day.succ_opt().unwrap_or(day);
    }
    day
}

thread_local! {
    static STARTS: std::cell::RefCell<HashMap<NaiveDate, Ms>> = Default::default();
}

/// The time zone may have changed, so days may begin at another time. Runs on the UI
/// thread, which works out all days.
pub fn time_zone_changed() {
    STARTS.with_borrow_mut(HashMap::clear);
}

/// When `day` begins (04:00 local), in ms.
pub fn day_start(day: NaiveDate) -> Ms {
    STARTS.with_borrow_mut(|starts| {
        *starts.entry(day).or_insert_with(|| {
            let naive = day.and_hms_opt(DAY_STARTS_AT, 0, 0).unwrap_or_default();
            Local.from_local_datetime(&naive).earliest().map_or(0, |t| t.timestamp_millis())
        })
    })
}

pub fn monday(day: NaiveDate) -> NaiveDate {
    day - Duration::days(day.weekday().num_days_from_monday() as i64)
}

/// The time studied from `from` until `to`, oldest first, overlaps joined. It looks only at
/// the stretches in that time, so it stays cheap enough to run every frame.
pub fn within(study: &[Study], open: Option<Span>, from: Ms, to: Ms) -> Vec<Span> {
    let inside: Vec<Study> = study.iter().filter(|s| s.end > from && s.start < to).copied().collect();
    let clipped = spans(&inside, open).into_iter().map(|(start, end)| (start.max(from), end.min(to)));
    clipped.filter(|(start, end)| end > start).collect()
}

/// Milliseconds studied on the days `from..to`.
pub fn studied(study: &[Study], open: Option<Span>, from: NaiveDate, to: NaiveDate) -> Ms {
    within(study, open, day_start(from), day_start(to)).into_iter().map(|(start, end)| end - start).sum()
}

/// Stretches with less than this between them are one session, with a short pause.
const SESSION_PAUSE: Ms = 5 * 60_000;

/// A row of the session list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Session {
    pub start: Ms,
    pub end: Ms,
    /// The time studied in it, without the pauses.
    pub studied: Ms,
    /// The timer still runs in it.
    pub open: bool,
}

/// The sessions on the days `from..to`, for each day that has any, latest first. Like all
/// time, one across 04:00 is split between its days.
pub fn sessions(study: &[Study], open: Option<Span>, from: NaiveDate, to: NaiveDate) -> Vec<(NaiveDate, Vec<Session>)> {
    let all = within(study, open, day_start(from), day_start(to));
    let mut days = Vec::new();
    for day in from.iter_days().take_while(|&day| day < to) {
        let (from, to) = (day_start(day), day_start(day + Duration::days(1)));
        let mut sessions: Vec<Session> = Vec::new();
        for &(start, end) in all.iter().filter(|s| s.1 > from && s.0 < to) {
            let (start, end) = (start.max(from), end.min(to));
            let runs = open.is_some_and(|open| open.0 < end && end == open.1);
            match sessions.last_mut() {
                Some(last) if start - last.end < SESSION_PAUSE => {
                    *last = Session { end, studied: last.studied + end - start, open: runs, ..*last };
                }
                _ => sessions.push(Session { start, end, studied: end - start, open: runs }),
            }
        }
        if !sessions.is_empty() {
            sessions.reverse();
            days.push((day, sessions));
        }
    }
    days.reverse();
    days
}

/// When the clock shows `hour:minute` on the study day `day`; before 04:00 that is on the
/// next date. A time skipped as the clocks go forward counts as the moment they do.
pub fn time_on(day: NaiveDate, hour: u32, minute: u32) -> Ms {
    let date = if hour < DAY_STARTS_AT { day + Duration::days(1) } else { day };
    let at = |minutes: i64| Local.from_local_datetime(&(date.and_time(chrono::NaiveTime::MIN) + Duration::minutes(minutes))).earliest();
    let minutes = i64::from(hour * 60 + minute);
    (minutes..minutes + 180).find_map(at).map_or_else(|| day_start(day), |t| t.timestamp_millis())
}

/// The session on the study day `day` between two times of the clock, given as hour and
/// minute. It may go on past 04:00 into the next study day, but then for 12 hours at most,
/// as an end before the start is more likely a mistake.
pub fn session_times(day: NaiveDate, start: (u32, u32), end: (u32, u32)) -> Option<Span> {
    let next = day + Duration::days(1);
    let start = time_on(day, start.0, start.1);
    let same_day = time_on(day, end.0, end.1);
    let end = if same_day > start { same_day } else { time_on(next, end.0, end.1) };
    (end <= day_start(next) || end - start <= 12 * 3_600_000).then_some((start, end))
}

/// Milliseconds studied on each day, with stretches split at 04:00.
pub fn per_day(study: &[Study], open: Option<Span>) -> BTreeMap<NaiveDate, Ms> {
    let mut days = BTreeMap::new();
    for (mut start, end) in spans(study, open) {
        while start < end {
            let day = study_day(start);
            let split = day_start(day + Duration::days(1)).min(end).max(start + 1);
            *days.entry(day).or_insert(0) += split - start;
            start = split;
        }
    }
    days
}

/// Milliseconds studied in each hour of the clock (0 to 23) on days in `from..to`.
pub fn per_hour(study: &[Study], open: Option<Span>, from: NaiveDate, to: NaiveDate) -> [Ms; 24] {
    let mut hours = [0; 24];
    let (from, to) = (day_start(from), day_start(to));
    for (start, end) in spans(study, open) {
        let (mut start, end) = (start.max(from), end.min(to));
        while start < end {
            let t = local(start);
            let next = (t.with_minute(0).and_then(|t| t.with_second(0)).and_then(|t| t.with_nanosecond(0)).unwrap_or(t)
                + Duration::hours(1))
            .timestamp_millis()
            .min(end)
            .max(start + 1);
            hours[t.hour() as usize] += next - start;
            start = next;
        }
    }
    hours
}

/// One line of a top list.
pub struct Entry {
    pub title: String,
    /// The artist under a song's title; empty for artists and podcasts.
    pub subtitle: String,
    /// The artist or show and album, which name the cover art.
    pub author: String,
    pub album: String,
    pub ms: Ms,
}

pub struct Top {
    pub songs: Vec<Entry>,
    pub artists: Vec<Entry>,
    pub podcasts: Vec<Entry>,
}

/// The songs, artists and podcasts heard most on days in `from..to`, `n` of each.
/// `open` is the song or podcast playing now.
pub fn top(listening: &[Listen], open: Option<&Listen>, from: NaiveDate, to: NaiveDate, n: usize) -> Top {
    let (from, to) = (day_start(from), day_start(to));
    let mut songs: HashMap<(&str, &str), Entry> = HashMap::new();
    let mut artists: HashMap<&str, Entry> = HashMap::new();
    let mut podcasts: HashMap<&str, Entry> = HashMap::new();
    let entry = |title: &str, subtitle: &str, l: &Listen| Entry {
        title: title.to_owned(),
        subtitle: subtitle.to_owned(),
        author: l.artist.clone(),
        album: l.album.clone(),
        ms: 0,
    };
    for l in listening.iter().chain(open) {
        let ms = l.end.min(to) - l.start.max(from);
        if ms <= 0 {
            continue;
        }
        match l.kind {
            Kind::Song => {
                songs.entry((&l.title, &l.artist)).or_insert_with(|| entry(&l.title, &l.artist, l)).ms += ms;
                artists.entry(&l.artist).or_insert_with(|| entry(&l.artist, "", l)).ms += ms;
            }
            Kind::Podcast => podcasts.entry(&l.artist).or_insert_with(|| entry(&l.artist, "", l)).ms += ms,
        }
    }
    let sorted = |entries: Vec<Entry>| {
        let mut v = entries;
        v.sort_by_key(|e| std::cmp::Reverse(e.ms));
        v.truncate(n);
        v
    };
    Top {
        songs: sorted(songs.into_values().collect()),
        artists: sorted(artists.into_values().collect()),
        podcasts: sorted(podcasts.into_values().collect()),
    }
}

/// The days of `from..to` an average counts: from the first day ever studied, up to and
/// including today.
pub fn counted_days(from: NaiveDate, to: NaiveDate, first: NaiveDate, today: NaiveDate) -> (NaiveDate, NaiveDate) {
    let from = from.max(first.min(today));
    (from, to.min(today + Duration::days(1)).max(from + Duration::days(1)))
}

/// The average study time per week over the days `from..to`.
pub fn per_week(days: &BTreeMap<NaiveDate, Ms>, from: NaiveDate, to: NaiveDate) -> Ms {
    let n = (to - from).num_days();
    if n <= 0 {
        return 0;
    }
    days.range(from..to).map(|(_, ms)| ms).sum::<Ms>() * 7 / n
}

/// The most days in a row with study time.
pub fn longest_streak(days: &BTreeMap<NaiveDate, Ms>) -> u32 {
    let (mut longest, mut run, mut last) = (0, 0, None);
    for (&day, _) in days.iter().filter(|(_, &ms)| ms > 0) {
        run = if last == Some(day - Duration::days(1)) { run + 1 } else { 1 };
        longest = longest.max(run);
        last = Some(day);
    }
    longest
}

const MONTHS: [&str; 12] =
    ["Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November", "Dezember"];

/// "14:03"
pub fn time(ms: Ms) -> String {
    local(ms).format("%H:%M").to_string()
}

/// "Heute", "Gestern" or "Montag, 2. März".
pub fn day_name(day: NaiveDate, today: NaiveDate) -> String {
    const DAYS: [&str; 7] = ["Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag", "Sonntag"];
    match (today - day).num_days() {
        0 => "Heute".to_owned(),
        1 => "Gestern".to_owned(),
        _ => format!("{}, {}. {}", DAYS[day.weekday().num_days_from_monday() as usize], day.day(), MONTHS[day.month0() as usize]),
    }
}

/// "3. März 2026"
pub fn date(day: NaiveDate) -> String {
    format!("{}. {} {}", day.day(), MONTHS[day.month0() as usize], day.year())
}

/// "März 2026"
pub fn month(day: NaiveDate) -> String {
    format!("{} {}", MONTHS[day.month0() as usize], day.year())
}

/// "2. – 8. März 2026", or as much of both dates as it takes.
pub fn date_range(first: NaiveDate, last: NaiveDate) -> String {
    let start = match (first.year() == last.year(), first.month() == last.month()) {
        (true, true) => format!("{}.", first.day()),
        (true, false) => format!("{}. {}", first.day(), MONTHS[first.month0() as usize]),
        _ => date(first),
    };
    format!("{start} – {}", date(last))
}

/// The time covered by the stretches and the open one, oldest first. Stretches that
/// overlap, such as a timer running on two devices at once or a Clock session imported
/// next to a Lernzeit one, are joined, so no moment counts twice.
fn spans(study: &[Study], open: Option<Span>) -> Vec<Span> {
    join(study.iter().map(|s| (s.start, s.end)).chain(open).filter(|(start, end)| end > start).collect())
}

/// "3 Std. 12 Min.", "45 Min.", "0 Min."
pub fn hours_minutes(ms: Ms) -> String {
    let minutes = ms.max(0) / 60_000;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} Min."),
        (h, 0) => format!("{h} Std."),
        (h, m) => format!("{h} Std. {m} Min."),
    }
}

/// "+15 Min." or "−1 Std. 5 Min.", for a change of the study time.
pub fn change(ms: Ms) -> String {
    format!("{}{}", if ms < 0 { "−" } else { "+" }, hours_minutes(ms.abs()))
}

/// "1:02:03" or "2:03" for the running timer.
pub fn clock(ms: Ms) -> String {
    let s = ms.max(0) / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn first_of_month(day: NaiveDate) -> NaiveDate {
    day.with_day(1).unwrap_or(day)
}

pub fn next_month(day: NaiveDate) -> NaiveDate {
    let (y, m) = if day.month() == 12 { (day.year() + 1, 1) } else { (day.year(), day.month() + 1) };
    NaiveDate::from_ymd_opt(y, m, 1).unwrap_or(day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> Ms {
        Local.with_ymd_and_hms(y, mo, d, h, mi, 0).earliest().unwrap().timestamp_millis()
    }

    #[test]
    fn late_night_counts_for_the_evening() {
        let s = Study { start: at(2026, 11, 16, 23, 0), end: at(2026, 11, 17, 1, 30), imported: false };
        let days = per_day(&[s], None);
        assert_eq!(days.len(), 1);
        assert_eq!(days[&NaiveDate::from_ymd_opt(2026, 11, 16).unwrap()], 150 * 60_000);
    }

    #[test]
    fn splits_at_four_in_the_morning() {
        let s = Study { start: at(2026, 11, 17, 3, 0), end: at(2026, 11, 17, 5, 0), imported: false };
        let days = per_day(&[s], None);
        assert_eq!(days[&NaiveDate::from_ymd_opt(2026, 11, 16).unwrap()], 60 * 60_000);
        assert_eq!(days[&NaiveDate::from_ymd_opt(2026, 11, 17).unwrap()], 60 * 60_000);
    }

    #[test]
    fn longest_streak_of_study_days() {
        let d = |day| NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        let days: BTreeMap<_, _> = [(d(1), 1), (d(2), 1), (d(4), 1), (d(5), 0), (d(6), 1), (d(7), 1), (d(8), 1)].into();
        assert_eq!(longest_streak(&days), 3, "a day with no time breaks the streak");
        assert_eq!(longest_streak(&BTreeMap::new()), 0);
        assert_eq!(date(d(3)), "3. November 2026");
    }

    #[test]
    fn hours_of_the_clock() {
        let s = Study { start: at(2026, 11, 17, 20, 30), end: at(2026, 11, 17, 22, 0), imported: false };
        let d = NaiveDate::from_ymd_opt(2026, 11, 17).unwrap();
        let h = per_hour(&[s], None, d, d + Duration::days(1));
        assert_eq!((h[20], h[21], h[22]), (30 * 60_000, 60 * 60_000, 0));
    }

    #[test]
    fn overlapping_stretches_count_once() {
        let s = |h0, m0, h1, m1| Study { start: at(2026, 11, 17, h0, m0), end: at(2026, 11, 17, h1, m1), imported: false };
        // One device 10:00-11:00, the other 10:30-11:30, and the open stretch 11:15-12:00.
        let study = [s(10, 0, 11, 0), s(10, 30, 11, 30)];
        let open = Some((at(2026, 11, 17, 11, 15), at(2026, 11, 17, 12, 0)));
        let d = NaiveDate::from_ymd_opt(2026, 11, 17).unwrap();
        assert_eq!(per_day(&study, open)[&d], 120 * 60_000);
        let h = per_hour(&study, open, d, d + Duration::days(1));
        assert_eq!((h[10], h[11]), (60 * 60_000, 60 * 60_000));
        assert_eq!(per_day(&[s(10, 0, 11, 0), s(12, 0, 13, 0)], None)[&d], 120 * 60_000, "gaps stay gaps");
    }

    #[test]
    fn study_days_across_the_year() {
        // Every 37 minutes through 2026, both clock changes included: the day changes
        // when the wall clock shows 04:00.
        let mut ms = at(2026, 1, 1, 0, 0);
        while ms < at(2027, 1, 1, 0, 0) {
            assert_eq!(study_day(ms), (local(ms).naive_local() - Duration::hours(4)).date(), "at {ms}");
            ms += 37 * 60_000;
        }
    }

    #[test]
    fn sessions_join_short_pauses_and_split_days() {
        let s = |d0, h0, m0, d1, h1, m1| Study { start: at(2026, 11, d0, h0, m0), end: at(2026, 11, d1, h1, m1), imported: false };
        let study = [s(16, 23, 0, 17, 4, 30), s(17, 9, 0, 17, 10, 0), s(17, 10, 3, 17, 11, 0), s(17, 11, 5, 17, 11, 30)];
        let open = Some((at(2026, 11, 17, 11, 32), at(2026, 11, 17, 11, 40)));
        let d = |day| NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        let days = sessions(&study, open, d(16), d(23));
        let rows: Vec<_> = days
            .iter()
            .flat_map(|(day, sessions)| sessions.iter().map(|s| (day.day(), time(s.start), time(s.end), s.studied / 60_000, s.open)))
            .collect();
        let row = |day, start: &str, end: &str, minutes, open| (day, start.to_owned(), end.to_owned(), minutes, open);
        assert_eq!(rows, vec![
            row(17, "11:05", "11:40", 33, true),
            row(17, "09:00", "11:00", 117, false),
            row(17, "04:00", "04:30", 30, false),
            row(16, "23:00", "04:00", 300, false),
        ]);
    }

    #[test]
    fn times_belong_to_the_study_day() {
        let d = NaiveDate::from_ymd_opt(2026, 11, 17).unwrap();
        assert_eq!((time_on(d, 4, 0), time_on(d, 23, 5)), (day_start(d), at(2026, 11, 17, 23, 5)));
        assert_eq!(time_on(d, 3, 59), at(2026, 11, 18, 3, 59), "after midnight it is still the same study day");
        let night = |end| session_times(d, (23, 0), end).map(|(start, end)| (time(start), end));
        assert_eq!(night((4, 0)), Some(("23:00".into(), at(2026, 11, 18, 4, 0))));
        assert_eq!(night((5, 0)), Some(("23:00".into(), at(2026, 11, 18, 5, 0))), "on into the next study day");
        assert_eq!(night((22, 0)), None, "the end is before the start");
        assert_eq!(session_times(d, (3, 0), (5, 0)), Some((at(2026, 11, 18, 3, 0), at(2026, 11, 18, 5, 0))));
    }

    #[test]
    fn studied_matches_the_days() {
        let s = |d0, h0, d1, h1| Study { start: at(2026, 11, d0, h0, 0), end: at(2026, 11, d1, h1, 0), imported: false };
        // Across 04:00, overlapping, and outside the range.
        let study = [s(16, 23, 17, 5), s(17, 3, 17, 6), s(17, 20, 17, 21), s(19, 10, 19, 11)];
        let open = Some((at(2026, 11, 18, 2, 0), at(2026, 11, 18, 4, 30)));
        let d = |day| NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        let days = per_day(&study, open);
        assert_eq!(studied(&study, open, d(17), d(18)), days[&d(17)]);
        assert_eq!(studied(&study, open, d(16), d(19)), days.range(d(16)..d(19)).map(|(_, ms)| ms).sum::<Ms>());
        assert_eq!(studied(&study, None, d(20), d(21)), 0);
    }

    #[test]
    fn averages_count_from_the_first_study_day_to_today() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let january = d(1, 1);
        let next_year = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        assert_eq!(counted_days(january, next_year, d(11, 17), d(12, 25)), (d(11, 17), d(12, 26)));
        assert_eq!(counted_days(d(12, 1), next_year, d(11, 17), d(12, 25)), (d(12, 1), d(12, 26)));
        assert_eq!(counted_days(d(11, 1), d(12, 1), d(10, 5), d(12, 25)), (d(11, 1), d(12, 1)), "a whole month in the past");
        assert_eq!(counted_days(d(12, 25), d(12, 26), d(12, 25), d(12, 25)), (d(12, 25), d(12, 26)));
    }

    #[test]
    fn averages_per_week() {
        let d = |day| NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        let days: BTreeMap<_, _> = [(d(2), 3_600_000), (d(10), 7_200_000)].into();
        // Two weeks from Monday the 2nd: 3 hours in all, 1.5 per week.
        assert_eq!(per_week(&days, d(2), d(16)), 5_400_000);
        assert_eq!(per_week(&days, d(16), d(16)), 0);
    }

    #[test]
    fn formats() {
        assert_eq!(hours_minutes(192 * 60_000), "3 Std. 12 Min.");
        assert_eq!(hours_minutes(45 * 60_000 + 59_000), "45 Min.");
        assert_eq!(clock(3_723_000), "1:02:03");
        assert_eq!(clock(123_000), "2:03");
    }
}
