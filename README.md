# Lernzeit

I study with Spotify playing and used the focus sessions in the Windows Clock app to time it. Two things bothered me. The Clock app shows little more than today's total, so I never knew how much I studied this week. And when I paused the music for a break, I often forgot to pause the clock, so the time was wrong.

Lernzeit is a study timer with optional Spotify playback sync. It keeps every session and shows how much you studied per day, week, month and year, at what time of day, and which songs, artists and podcasts you listened to while studying.

<p>
  <img src="docs/timer.png" alt="The timer" width="32%">
  <img src="docs/sessions.png" alt="The sessions of a week" width="32%">
  <img src="docs/stats.png" alt="The month statistics" width="32%">
</p>

The app is in German.

## Install

Windows 10 or 11 (64-bit). Download the latest `Lernzeit-Setup` from the [releases page](https://github.com/Nikityyy/lernzeit/releases/latest) and open it. It installs for your Windows account, adds Lernzeit to the Start menu, and offers a desktop shortcut. It needs no admin password or internet connection.

The button at the top left looks for updates. Lernzeit also looks on its own: at launch, every hour, and more often while its window is open. When there is a new release, the button turns red with an arrow pointing down. Click it and the new version opens in the same place, with a running timer carrying on without a gap. Nothing is installed until you click. The new version is downloaded beforehand and checked against its SHA-256 checksum, and if it does not start, the old one keeps running. **Automatisch nach Updates suchen** in Settings turns the automatic check off.

To update from 0.1.6 or older, quit Lernzeit from its tray menu and run the newer installer. Your history stays in `%APPDATA%\Lernzeit`. Uninstalling removes the app and shortcuts but keeps that history.

The installer is not code-signed yet, so Windows may show an unknown-publisher or SmartScreen warning. The release includes a SHA-256 checksum. `Lernzeit.exe` is the same program under its plain name, which runs without installing.

To build it yourself, install [Rust](https://rustup.rs) with the Windows MSVC build tools and run `cargo build --release --locked`; `cargo test --locked` runs the tests. `powershell -File .\build-installer.ps1` writes the release files. For a release, GitHub does both when a version tag is pushed and keeps the result as a draft until it is published. The app installs itself when it runs as `Lernzeit-Setup-<version>.exe`, so the setup is a renamed copy of `Lernzeit.exe`; `Lernzeit.exe --uninstall` removes it again.

## Use

Press the red button or the space bar to start the timer. Lernzeit never starts it on its own; music alone does not count as study time. The timer shows everything you studied today, on all your PCs, and starts again from zero at 4:00. When the PC goes to sleep the timer pauses, and the time asleep does not count.

- **Forgot to start or stop?** **Zeit anpassen** under the button adds minutes to today or takes them out, also while the timer runs. Added time goes before now, where nothing counted yet; time taken out is what you studied last.
- **Sessions**: **Sitzungen** lists every session, a week at a time. Click one to change its start or end or to delete it, or add one you did not record.
- **Spotify**: the timer keeps running when playback stops. Enable **Spotify pausiert den Timer** in Settings if you want Spotify playback to pause and resume the timer. A timer you paused yourself stays paused.
- **Taskbar timer**: see elapsed study time beside the notification area on the primary display. Drag the timer horizontally to move it. **Timer in der Taskleiste** in Settings controls visibility.
- **Space bar**: in Settings you choose what it pauses: the timer and the music, only the timer (the music keeps playing), or only the music. **Shift + space** pauses something else, only the music unless you choose otherwise.
- **Closing the window** keeps Lernzeit in the tray. Quit it from the tray menu.
- **Statistics**: per week, month and year, back to your first one with the arrows or the arrow keys, and in total since your first study day with your records, with the average per day and per week. **Als CSV exportieren** in Settings saves your sessions and music as two CSV files in Downloads, ready for Excel.
- **Several PCs**: if OneDrive is set up, Lernzeit shares your history between all PCs signed in to the same OneDrive, with no account or setup. Settings shows how many devices take part, and **Über OneDrive synchronisieren** turns it off.

A study day ends at 4:00 in the morning, so a session past midnight counts for the day you started it. Spotify Free ads are not counted as music.

On first launch, Lernzeit takes over every focus session (Fokussitzung) recorded in the Windows Clock app, so the time you already tracked is not lost. Close the Clock app first: while it is open, Windows locks its data, and Lernzeit tries again on the next launch.

## How it works

Lernzeit reads Spotify through Windows' media controls, the same ones behind the media keys and the volume flyout. It needs no Spotify account or login, and it works with the Spotify desktop app only.

Sessions and listening go into two JSON Lines files, one line per stretch, and changes you make by hand into a third. A recorded line is never changed, so a change applies on every PC, also to sessions another one recorded. A running session is saved every 30 seconds, so a crash or shutdown loses at most that much.

With OneDrive, each PC also copies these files into its own folder in `OneDrive\Lernzeit` after every change and reads the other PCs' folders once a minute. Every file has a single writer, so OneDrive never has a conflict to resolve. Time recorded on two PCs at once counts once. `%APPDATA%\Lernzeit` stays the master copy, so nothing is lost when OneDrive is offline, and a PC whose `%APPDATA%` was wiped takes its history back from OneDrive. Settings stay per PC.

## License

MIT
