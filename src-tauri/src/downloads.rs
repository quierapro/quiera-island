//! Watches the user's Downloads folder for completed browser downloads
//! (Chromium `.crdownload` and Firefox `.part`) and announces them on the island.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use tauri::{AppHandle, Manager};

use crate::peeks::{self, SystemPeek};

const POLL_EVERY: Duration = Duration::from_millis(1500);

pub fn start(app: &AppHandle) {
    let Ok(downloads_dir) = app.path().download_dir() else {
        log::warn!("downloads: could not resolve user Downloads folder");
        return;
    };
    let handle = app.clone();
    std::thread::spawn(move || watch_loop(handle, downloads_dir));
}

fn is_temp_download(name: &str) -> bool {
    name.ends_with(".crdownload") || name.ends_with(".part")
}

fn strip_temp_suffix(name: &str) -> &str {
    name.strip_suffix(".crdownload")
        .or_else(|| name.strip_suffix(".part"))
        .unwrap_or(name)
}

/// Resolves the real completed filename when a `.crdownload` or `.part` file disappears.
pub fn completed_download_name(
    temp_name: &str,
    current_files: &HashSet<String>,
    newest_appeared: Option<&str>,
) -> Option<String> {
    let candidate = strip_temp_suffix(temp_name);
    if current_files.contains(candidate) {
        return Some(candidate.to_owned());
    }
    newest_appeared.map(str::to_owned)
}

fn watch_loop(app: AppHandle, dir: PathBuf) {
    let mut active_temps: HashSet<String> = HashSet::new();
    let mut known_files: HashSet<String> = snapshot_names(&dir);

    loop {
        std::thread::sleep(POLL_EVERY);
        if !crate::settings::get().peeks.downloads {
            active_temps.clear();
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };

        let mut current_temps: HashSet<String> = HashSet::new();
        let mut current_files: HashSet<String> = HashSet::new();

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_temp_download(name) {
                current_temps.insert(name.to_owned());
            } else if !name.ends_with(".tmp") {
                current_files.insert(name.to_owned());
            }
        }

        let newest = newest_new_file(&dir, &known_files, &current_files);
        for temp in &active_temps {
            if !current_temps.contains(temp)
                && let Some(name) =
                    completed_download_name(temp, &current_files, newest.as_deref())
            {
                peeks::announce(&app, SystemPeek::Download { name });
            }
        }

        active_temps = current_temps;
        known_files = current_files;
    }
}

fn snapshot_names(dir: &PathBuf) -> HashSet<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return HashSet::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            p.is_file()
                .then(|| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
                .flatten()
        })
        .collect()
}

fn newest_new_file(
    dir: &PathBuf,
    before: &HashSet<String>,
    now: &HashSet<String>,
) -> Option<String> {
    let mut best: Option<(SystemTime, String)> = None;
    for name in now.difference(before) {
        let modified = dir
            .join(name)
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _)| modified > *t) {
            best = Some((modified, name.clone()));
        }
    }
    best.map(|(_, name)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_chromium_and_firefox_completed_names() {
        let files: HashSet<String> = ["archive.zip".into(), "installer.exe".into()].into();
        assert_eq!(
            completed_download_name("archive.zip.crdownload", &files, None).as_deref(),
            Some("archive.zip")
        );
        assert_eq!(
            completed_download_name("archive.zip.part", &files, None).as_deref(),
            Some("archive.zip")
        );
        assert_eq!(
            completed_download_name("Unconfirmed 48291.crdownload", &files, Some("installer.exe"))
                .as_deref(),
            Some("installer.exe")
        );
        assert_eq!(
            completed_download_name("cancelled.zip.crdownload", &files, None),
            None
        );
    }
}
