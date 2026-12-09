//! "Als CSV exportieren": the study history and the music heard while studying, as two
//! CSV files in the Downloads folder. Semicolons, decimal commas and a byte order mark
//! let German Excel open them with a double click.

use crate::store::{Kind, Listen, Ms, Study};
use chrono::{Local, TimeZone};
use std::path::PathBuf;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

/// Writes both files and returns the path of the study file.
pub fn to_downloads(study: &[Study], listening: &[Listen]) -> std::io::Result<PathBuf> {
    let dir = downloads().ok_or_else(|| std::io::Error::other("no Downloads folder"))?;
    let today = Local::now().format("%Y-%m-%d");
    let study_path = dir.join(format!("Lernzeit-Lernzeiten-{today}.csv"));
    std::fs::write(&study_path, study_csv(study))?;
    std::fs::write(dir.join(format!("Lernzeit-Musik-{today}.csv")), listening_csv(listening))?;
    Ok(study_path)
}

fn downloads() -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None).ok()?;
        let result = path.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(path.0 as *const _));
        result
    }
}

const BOM: &str = "\u{feff}";

fn study_csv(study: &[Study]) -> String {
    let mut csv = format!("{BOM}Datum;Beginn;Ende;Minuten;Quelle\r\n");
    for s in study {
        let source = if s.imported { "Uhr-App" } else { "Lernzeit" };
        csv += &row(&[&date(s.start), &time(s.start), &time(s.end), &minutes(s.end - s.start), source]);
    }
    csv
}

fn listening_csv(listening: &[Listen]) -> String {
    let mut csv = format!("{BOM}Datum;Beginn;Ende;Minuten;Art;Titel;Künstler;Album\r\n");
    for l in listening {
        let kind = match l.kind {
            Kind::Song => "Song",
            Kind::Podcast => "Podcast",
        };
        csv += &row(&[&date(l.start), &time(l.start), &time(l.end), &minutes(l.end - l.start), kind, &l.title, &l.artist, &l.album]);
    }
    csv
}

fn row(fields: &[&str]) -> String {
    let quoted: Vec<String> = fields
        .iter()
        .map(|f| if f.contains([';', '"', '\n', '\r']) { format!("\"{}\"", f.replace('"', "\"\"")) } else { (*f).to_owned() })
        .collect();
    quoted.join(";") + "\r\n"
}

fn local(ms: Ms) -> chrono::DateTime<Local> {
    Local.timestamp_millis_opt(ms).single().unwrap_or_default()
}

fn date(ms: Ms) -> String {
    local(ms).format("%d.%m.%Y").to_string()
}

fn time(ms: Ms) -> String {
    local(ms).format("%H:%M:%S").to_string()
}

/// "12,5": minutes with one decimal, as German Excel reads numbers.
fn minutes(ms: Ms) -> String {
    let tenths = (ms.max(0) + 3_000) / 6_000;
    format!("{},{}", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_excel_friendly_csv() {
        let start = Local.with_ymd_and_hms(2026, 12, 8, 14, 3, 0).unwrap().timestamp_millis();
        let csv = study_csv(&[Study { start, end: start + 750_000, imported: false }]);
        assert_eq!(csv, "\u{feff}Datum;Beginn;Ende;Minuten;Quelle\r\n08.12.2026;14:03:00;14:15:30;12,5;Lernzeit\r\n");
        let song = Listen { start, end: start + 60_000, kind: Kind::Song, title: "Say \"Hi\"; Bye".into(), artist: "A".into(), album: String::new() };
        assert!(listening_csv(&[song]).ends_with(";Song;\"Say \"\"Hi\"\"; Bye\";A;\r\n"));
    }
}
