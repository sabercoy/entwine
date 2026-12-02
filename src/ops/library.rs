//! Changing the library itself: removing apps and versions, renaming,
//! pinning, and rescanning its folders.

use super::*;

/// Remove an app from the library, and move its folder (all its versions,
/// and its data) to the Trash.
pub fn remove_app(state: &mut State, name: &str) -> Result<Done, String> {
    let app = state.app(name).ok_or_else(|| not_in_library(name))?;
    if let Some(why) = state.app_folder(name).as_deref().and_then(running_from) {
        return Err(why);
    }
    // Its own desktop entries that Entwine changed go too (Entwine's go once it's saved).
    let problems = crate::desktop_entry::removing(state, app);
    let folder = state.remove_app(name).ok_or("Its folder name isn't safe to remove")?;
    let mut done = Done::new(format!("Removed “{name}”"));
    done.problems = problems;
    done.trash(&folder);
    Ok(done.saved(state))
}

/// Remove one version of an app, and move its folder to the Trash. The
/// only version left can't be removed (that's removing the app), unless
/// its file is missing; then the app goes too, but not its data.
pub fn remove_version(state: &mut State, name: &str, version: &str) -> Result<Done, String> {
    if state.app(name).is_none() {
        return Err(not_in_library(name));
    }
    if let Some(why) = state.version_folder(name, version).as_deref().and_then(running_from) {
        return Err(why);
    }
    // Found first: once its last version goes, so does the app, and with
    // it where it's kept.
    let app_folder = state.app_folder(name);
    let folder = state.remove_version(name, version)?;
    let last = state.app(name).is_none();
    let mut done = Done::new(match last {
        true => format!("Removed “{name}” {version}, its last version, so “{name}” is no longer in the library"),
        false => format!("Removed “{name}” {version}"),
    });
    done.trash(&folder);
    // That was its last version, so the app is gone too: don't leave its
    // chosen icon behind for a future app with the same name. Its folders
    // then go if nothing else is in them. (Its data stays: that's only
    // ever removed along with the app, on asking.)
    if last && let Some(app_folder) = app_folder {
        let _ = files::remove_icon(&app_folder);
        let _ = std::fs::remove_dir(app_folder.join(VERSIONS));
        let _ = std::fs::remove_dir(&app_folder);
    }
    Ok(done.saved(state))
}

/// Rename an app, and its folder to match. Returns its new name (the one
/// asked for, tidied up) along with how it went.
pub fn rename_app(state: &mut State, name: &str, new_name: &str) -> Result<(String, Done), String> {
    if state.app(name).is_none() {
        return Err(not_in_library(name));
    }
    let from = state.app_folder(name);
    let new = state.rename_app(name, new_name)?;
    if new == name {
        return Ok((new, Done::new(format!("“{name}” already has that name"))));
    }
    let mut done = Done::new(format!("Renamed “{name}” to “{new}”"));
    // Its own desktop entries go on starting it, from its folder's new name.
    if let (Some(from), Some(to)) = (from, state.app_folder(&new)) {
        done.problems = crate::desktop_entry::moved(&from, &to);
    }
    Ok((new, done.saved(state)))
}

/// Pin a version of an app, so it's the one that runs even once newer
/// ones are added, or (`None`) unpin it, so the newest runs.
pub fn pin(state: &mut State, name: &str, version: Option<&str>) -> Result<Done, String> {
    let app = state.app(name).ok_or_else(|| not_in_library(name))?;
    let done = match version {
        Some(version) => {
            if !app.versions.iter().any(|v| v.version_name == version) {
                return Err(format!("“{name}” has no version {version}"));
            }
            Done::new(format!("Pinned “{name}” {version}: it's the version that runs, even once newer ones are added"))
        }
        None if app.pinned_version.is_none() => return Ok(Done::new(format!("“{name}” isn't pinned"))),
        None => Done::new(format!("Unpinned “{name}”: its newest version runs")),
    };
    state.pin_version(name, version);
    Ok(done.saved(state))
}

/// What a rescan found that it couldn't put right itself.
#[derive(Debug, Default)]
pub struct Scanned {
    /// What's worth telling: apps followed to a renamed folder, apps on a
    /// drive that isn't connected, folders that couldn't be read.
    pub notes: Vec<String>,
    /// (app, version), for each version whose file is gone (apart from
    /// those of apps that aren't available: a note says why).
    pub missing: Vec<(String, String)>,
    /// Files in the library folder that aren't in the library, which the
    /// user can choose to add (see `add_unknown`).
    pub unknown: Vec<Unknown>,
    /// Apps whose files changed: that updated themselves (see
    /// `check_changes`). Also in `notes`.
    pub noticed: Vec<Noticed>,
}

/// Compare the library folders with the library, repair what's safe, and
/// report the rest (see `scan`). The window does this when it opens, and
/// a command before it starts (`origin`: which, for the update log, if an
/// app updated itself). `installing`: whether anything is being
/// installed, in which case partial copies are left alone (an install's
/// own looks just like one left over from a crash).
pub fn rescan(state: &mut State, installing: bool, origin: crate::update_log::Origin) -> Scanned {
    let mut scanned = Scanned::default();
    let root = state.defaults.library_location.clone();
    if !installing && let Err(e) = scan::clean_up(&root) {
        scanned.notes.push(format!("Couldn't clean up leftovers in {}: {e}", home_relative(&root)));
    }
    let mut disk = match scan::scan(&root) {
        Ok(disk) => disk,
        Err(e) => {
            scanned.notes.push(format!("Couldn't read the library folder: {e}"));
            return scanned;
        }
    };

    // Apps kept elsewhere: each looked for in its own folder, and only
    // there. (A folder in the library folder with the same name isn't it:
    // it may be left from a move cut short.) Nothing else in the folders
    // they're in is ever looked at: those are the user's.
    let elsewhere: Vec<(String, PathBuf, Option<PathBuf>)> = state
        .apps
        .iter()
        .filter_map(|app| Some((app.name.clone(), app.overrides.library_location.clone()?)))
        .map(|(name, location)| {
            let folder = state.app_folder(&name);
            (name, location, folder)
        })
        .collect();
    disk.retain(|app| !elsewhere.iter().any(|(name, ..)| *name == app.name));
    for (name, location, folder) in &elsewhere {
        if !location.is_dir() {
            scanned.notes.push(format!("“{name}” isn't available: {}", state::unavailable(location)));
            continue;
        }
        let Some(folder) = folder else { continue };
        if !installing && let Err(e) = scan::clean_up_app(folder) {
            scanned.notes.push(format!("Couldn't clean up leftovers in {}: {e}", home_relative(folder)));
        }
        match scan::scan_app(folder, name) {
            Ok(app) => disk.push(app),
            Err(e) => scanned.notes.push(format!("Couldn't read {}: {e}", folder.display())),
        }
    }

    let report = scan::reconcile(state, &disk);
    for (old, new) in &report.renamed {
        scanned.notes.push(format!("“{old}” was renamed to “{new}” in the library folder; the library follows it"));
        scanned.notes.extend(crate::desktop_entry::moved(&root.join(old), &root.join(new)));
    }
    if !report.renamed.is_empty()
        && let Some(problem) = state.save_problem()
    {
        scanned.notes.push(problem);
    }
    // Apps that updated themselves, put right (not while anything's being
    // installed: its file may be on its way).
    if !installing {
        let checked = check_changes(state, None, origin);
        scanned.notes.extend(checked.notes());
        scanned.noticed = checked.noticed;
    }
    // Their versions are missing too (so they can't be launched), but that
    // they're unavailable says why. (Not those just found again, above.)
    scanned.missing = report.missing;
    scanned.missing.retain(|(app, version)| state.app(app).is_some_and(|app| app.versions.iter().any(|v| v.version_name == *version && v.missing)));
    scanned.missing.retain(|(app, _)| !elsewhere.iter().any(|(name, location, _)| name == app && !location.is_dir()));
    scanned.unknown = report.unknown;
    // And the desktop entries with the library.
    scanned.notes.extend(crate::desktop_entry::sync(state).problems);
    scanned
}

/// Add files a rescan found in the library folder (see `Scanned`) to the
/// library, where they are: nothing is moved.
pub fn add_unknown(state: &mut State, unknown: &[Unknown]) -> Done {
    let (mut added, mut skipped) = (0, 0);
    for found in unknown {
        let Some(folder) = state.version_folder(&found.app, &found.version) else {
            skipped += 1;
            continue;
        };
        let path = folder.join(CORE).join(&found.file);
        let executable = std::fs::metadata(&path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
        let Ok(info) = inspect::inspect(&path) else {
            skipped += 1;
            continue;
        };
        match state.adopt(&info, &found.app, &found.version, executable) {
            Some(Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. }) => {
                added += 1;
                if let Some(icon) = &info.meta.icon
                    && files::find_version_icon(&folder).is_none()
                {
                    let _ = files::save_version_icon(&folder, &icon.0);
                }
            }
            _ => skipped += 1,
        }
    }
    let mut message = format!("Added {added} to the library");
    if skipped > 0 {
        message += &format!("; {skipped} weren't programs and were left as they are");
    }
    Done::new(message).saved(state)
}

/// A rescan's missing versions, in a sentence.
pub fn missing_message(missing: &[(String, String)]) -> Option<String> {
    match missing {
        [] => None,
        [(app, version)] => Some(format!("“{app}” {version} is missing: its file isn't in its folder")),
        many => Some(format!("{} versions are missing: their files aren't in their folders", many.len())),
    }
}

/// How many files a rescan found that aren't in the library, in a sentence.
pub fn unknown_message(unknown: &[Unknown]) -> String {
    match unknown.len() {
        1 => "1 file in the library folder isn't in the library".to_string(),
        n => format!("{n} files in the library folder aren't in the library"),
    }
}
