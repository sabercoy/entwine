//! Versions whose file changed after it was installed: what an app that
//! updates itself does (PhotoCraft's own updater, say, or Electron's). No
//! one can tell beforehand how an app will go about it, so Entwine looks
//! for what it did: a version's file that isn't the size, or wasn't last
//! changed when, it was (see `Version::modified`), or one that's gone with
//! another AppImage in its place. Then the record is put right: the file is
//! read again, and the version takes the name of the version it is now.
//!
//! Only once the app's done: the file has been left alone a while (it's
//! not still being written), and nothing is running from the version's
//! folder (an updater often starts the new version straight away, from the
//! same path, so its folder can't be renamed yet). Until then it's left as
//! it is, and looked at again next time.

use std::cmp::Ordering;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::*;
use crate::update_log::{self, Entry, Kind, Origin};

/// How long a changed file must have been left alone before it's read.
const SETTLED: Duration = Duration::from_secs(10);

/// How far a file's time may differ and it's still the same file: copied to
/// another drive (an app moved there), it may only keep it to the second,
/// or (FAT, exFAT) to two seconds.
const LEEWAY: i64 = 2;

/// Look for versions whose files changed since they were installed (see the
/// module's notes), and put the library right about them, renaming their
/// folders to match. `only`: just this app's. A version seen for the first
/// time (added before Entwine looked) is noted as it is now, if it's still
/// the size it was added at. Saves if anything changed. Returns what's
/// worth telling.
pub fn check_changes(state: &mut State, only: Option<&str>, origin: Origin) -> Checked {
    let mut checked = Checked::default();
    let mut changed = false;
    // Where processes are running from, looked up once it's needed.
    let mut running: Option<Vec<PathBuf>> = None;
    let names: Vec<String> = state.apps.iter().map(|app| app.name.clone()).filter(|name| only.is_none_or(|only| only == name)).collect();
    for name in names {
        let versions: Vec<String> = state.app(&name).map(|app| app.versions.iter().map(|v| v.version_name.clone()).collect()).unwrap_or_default();
        for version in versions {
            match look(state, &name, &version, &mut running) {
                Look::Same => {}
                Look::First(modified) => {
                    if let Some(entry) = version_mut(state, &name, &version) {
                        entry.modified = Some(modified);
                        changed = true;
                    }
                }
                Look::Changed(found) => {
                    checked.noticed.push(correct(state, &name, &version, *found, origin));
                    changed = true;
                }
            }
        }
    }
    if changed {
        checked.problem = state.save_problem();
    }
    checked
}

/// What `check_changes` found, and put right.
#[derive(Debug, Default)]
pub struct Checked {
    /// Each version whose file changed.
    pub noticed: Vec<Noticed>,
    /// Why what was put right couldn't be saved, if it couldn't.
    pub problem: Option<String>,
}

impl Checked {
    /// All of it, to tell.
    pub fn notes(&self) -> Vec<String> {
        self.noticed.iter().map(|noticed| noticed.message.clone()).chain(self.problem.clone()).collect()
    }
}

/// A version whose file changed (see `check_changes`).
#[derive(Debug, Clone)]
pub struct Noticed {
    pub app: String,
    /// The version it is now, if the file says it's another: it updated itself.
    pub to: Option<String>,
    /// What happened, and what was done about it, in a sentence or two.
    pub message: String,
}

impl Noticed {
    /// What happened, as a notification's title.
    pub fn title(&self) -> String {
        match &self.to {
            Some(to) => format!("{} updated itself to {to}", self.app),
            None => format!("{}'s file changed", self.app),
        }
    }
}

/// What looking at a version's file found.
enum Look {
    /// As it was, or not to be looked at (yet).
    Same,
    /// Seen for the first time, as it was added: when it was last changed.
    First(i64),
    /// Changed since, and settled: what it is now.
    Changed(Box<Found>),
}

/// A version's file as it is now, changed since it was installed.
struct Found {
    /// Its file's name, if that's changed too (another AppImage in its place).
    file_name: Option<String>,
    size: u64,
    modified: i64,
    info: Inspection,
}

fn look(state: &State, name: &str, version: &str, running: &mut Option<Vec<PathBuf>>) -> Look {
    let Some(entry) = state.app(name).and_then(|app| app.versions.iter().find(|v| v.version_name == version)) else { return Look::Same };
    // Unpacked, it isn't an AppImage any more, for its updater to replace.
    if entry.unpacked {
        return Look::Same;
    }
    let (Some(folder), Some(core)) = (state.version_folder(name, version), state.core_folder(name, version)) else { return Look::Same };
    // Gone, with (just) another AppImage in its folder: an updater that
    // downloaded the new one beside it, then deleted it.
    let replacement = match entry.missing {
        true => match replacement(&core, &entry.file_name) {
            Some(file) => Some(file),
            None => return Look::Same,
        },
        false => None,
    };
    let Some(path) = state.version_file(name, entry).map(|path| replacement.as_ref().map_or(path, |file| core.join(file))) else { return Look::Same };
    let Ok(meta) = std::fs::metadata(&path) else { return Look::Same };
    let (size, modified) = (meta.len(), meta.mtime());
    if replacement.is_none() {
        match entry.modified {
            Some(was) if size == entry.size && (modified - was).abs() <= LEEWAY => return Look::Same,
            None if size == entry.size => return Look::First(modified),
            _ => {}
        }
    }
    let age = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_secs() as i64) - modified;
    if age < SETTLED.as_secs() as i64 {
        return Look::Same;
    }
    let running = running.get_or_insert_with(running_from);
    if running.iter().any(|path| path.starts_with(&folder)) {
        return Look::Same;
    }
    match inspect::inspect(&path) {
        Ok(info) if info.kind.is_program() => Look::Changed(Box::new(Found { file_name: replacement, size, modified, info })),
        // Not readable (yet), or not a program: looked at again next time.
        _ => Look::Same,
    }
}

/// The only AppImage in a version's `core` folder, other than its own
/// `file_name` (which is gone): the AppImage that took its place.
fn replacement(core: &Path, file_name: &str) -> Option<String> {
    let mut found = std::fs::read_dir(core).ok()?.filter_map(Result::ok).filter(|entry| {
        let name = entry.file_name();
        name != file_name && !name.to_string_lossy().starts_with('.') && inspect::kind_of(&entry.path()).is_ok_and(|kind| kind == inspect::Kind::AppImage)
    });
    let only = found.next()?;
    found.next().is_none().then(|| only.file_name().to_string_lossy().into_owned())
}

/// The files the user's processes are running: each one's program, and
/// the files named on its command line (a script's, say). (Others' can't
/// be read, and never run from the library.)
fn running_from() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    let mut paths = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        if !entry.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        // (A program replaced while it runs is "… (deleted)".)
        if let Ok(exe) = std::fs::read_link(entry.path().join("exe")) {
            paths.push(PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)")));
        }
        if let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) {
            let args = cmdline.split(|&b| b == 0).map(|arg| PathBuf::from(String::from_utf8_lossy(arg).into_owned()));
            paths.extend(args.filter(|arg| arg.is_absolute()));
        }
    }
    paths
}

fn version_mut<'a>(state: &'a mut State, name: &str, version: &str) -> Option<&'a mut state::Version> {
    state.app_mut(name)?.versions.iter_mut().find(|v| v.version_name == version)
}

/// Put the library right about a version whose file changed (`found`): it
/// takes the name of the version the file says it is now, if that's
/// another, and its folder is renamed to match; what was known about its
/// old file (its checksum, its release, the details kept from it) goes.
/// Returns what happened, to tell.
fn correct(state: &mut State, name: &str, version: &str, found: Found, origin: Origin) -> Noticed {
    let Found { file_name, size, modified, info } = found;
    let now = info.meta.version.as_deref().and_then(|v| state::check_folder_name(v).ok()).filter(|now| now != version);
    let taken = now.as_ref().is_some_and(|now| state.app(name).is_some_and(|app| app.versions.iter().any(|v| v.version_name == *now)));
    // Renamed only where nothing's in the way.
    let renamed = match (&now, state.version_folder(name, version)) {
        (Some(now), Some(from)) if !taken => {
            let to = from.with_file_name(now);
            (!to.exists() && std::fs::rename(&from, &to).is_ok()).then(|| now.clone())
        }
        _ => None,
    };
    let folder_name = renamed.clone().unwrap_or_else(|| version.to_string());
    if let Some(app) = state.app_mut(name) {
        if let Some(at) = app.versions.iter().position(|v| v.version_name == version) {
            let mut entry = app.versions.remove(at);
            entry.version_name = folder_name.clone();
            if let Some(file_name) = &file_name {
                entry.file_name = file_name.clone();
            }
            entry.size = size;
            entry.modified = Some(modified);
            entry.sha256 = None;
            entry.sha512 = None;
            entry.sha1 = None;
            entry.asset_id = None;
            entry.missing = false;
            // Back in age order (see `App::add_version`).
            let at = app.versions.iter().position(|v| crate::version::compare(&folder_name, &v.version_name) == Some(Ordering::Less)).unwrap_or(app.versions.len());
            app.versions.insert(at, entry);
        }
        // A pin is on the version that's there, whatever it's called now.
        if renamed.is_some() && app.pinned_version.as_deref() == Some(version) {
            app.pinned_version = Some(folder_name.clone());
        }
    }
    // What was kept from its old file: its own desktop entry (read again
    // when it's next needed), and its icon.
    if let Some(folder) = state.version_folder(name, &folder_name) {
        let _ = std::fs::remove_file(folder.join(state::ASSETS).join(crate::desktop_entry::PACKAGED));
        if let Some(icon) = &info.meta.icon {
            let _ = files::save_version_icon(&folder, &icon.0);
        }
    }
    let mut said = match (&now, renamed, taken) {
        (Some(now), Some(_), _) => format!("“{name}” updated itself: its version {version} is {now} now"),
        (Some(now), None, true) => format!("“{name}” {version} updated itself to {now}, which it also has as a version of its own"),
        (Some(now), None, false) => format!("“{name}” {version} updated itself to {now}, but its folder couldn't be renamed to match"),
        (None, ..) => format!("“{name}” {version}'s file changed since it was added: it may have updated itself"),
    };
    // It's another version now, so it updates itself. (A file that changed
    // without saying so may just have been edited.)
    if let Some(now) = &now {
        let reason = leave_updates_to_it(state, name);
        if let Some(reason) = &reason {
            said += &format!(". {reason}");
        }
        let entry = Entry { from: Some(version.to_string()), to: Some(now.clone()), reason, ..Entry::new(name, origin, Kind::UpdatedItself) };
        update_log::record(entry);
    }
    Noticed { app: name.to_string(), to: now, message: said }
}

/// For an app seen updating itself: its Auto update turned off, so Entwine
/// and it don't both update it, if it had the library's (and that's on).
/// One of its own is the user's choice: left as it is, with how to keep
/// the app from updating itself instead. Returns what's to be said of
/// that, if anything: for the notice, and the update log.
fn leave_updates_to_it(state: &mut State, name: &str) -> Option<String> {
    let app = state.app(name)?;
    let on = state.auto_update(app) != AutoUpdate::Off;
    match app.overrides.auto_update {
        None if on => {
            state.app_mut(name)?.overrides.auto_update = Some(AutoUpdate::Off);
            Some("Auto update is off for it now, so Entwine and it don't both update it".into())
        }
        Some(_) if on => Some(format!("Its Auto update is on, though: to keep it from updating itself, {}", keep_from_updating_itself(app))),
        _ => None,
    }
}

/// How to keep an app from updating itself, so Entwine's the one that does:
/// "turn off its own updates…".
pub fn keep_from_updating_itself(app: &state::App) -> &'static str {
    match app.kind {
        // (Unpacked, an AppImage's updater usually can't find its file.)
        state::AppType::AppImage if !app.unpack => "turn off its own updates, in its settings, or turn on Unpack",
        _ => "turn off its own updates, in its settings",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_running_is_known() {
        let this = std::env::current_exe().unwrap();
        assert!(running_from().contains(&this), "this test's own program");
    }
}
