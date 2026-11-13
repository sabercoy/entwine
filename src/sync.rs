//! Keeping the library folder and `entwine.json` in step.
//!
//! The two can't be changed together atomically, so instead:
//! - each change is ordered so a crash leaves extra files behind, never a
//!   library entry pointing at files that aren't there (files first when
//!   adding, `entwine.json` first when removing);
//! - this module compares them (at startup, and from "Rescan Library
//!   Folder") and repairs what it safely can:
//!   - a library from before apps had `versions` and `data` folders is
//!     moved into them (see `migrate_layout`);
//!   - leftover partial copies and empty version folders are deleted
//!     (nothing else is ever deleted here);
//!   - versions whose files are gone are marked missing;
//!   - an app whose folder was renamed outside Entwine is followed;
//!   - folders the library doesn't know about are reported, so the user can
//!     choose to add them.

use std::fs;
use std::io;
use std::path::Path;

use crate::files::{self, PARTIAL};
use crate::state::{DATA, State, VERSIONS, is_plain};

/// An app folder in the library folder, as found on disk.
#[derive(Debug, Clone)]
pub struct DiskApp {
    pub name: String,
    pub versions: Vec<DiskVersion>,
}

/// A version folder, and what's at the top of it: the files that could be
/// its program (not icons, partial copies or hidden files), and folders.
#[derive(Debug, Clone)]
pub struct DiskVersion {
    pub name: String,
    pub files: Vec<String>,
    pub folders: Vec<String>,
}

impl DiskVersion {
    /// Whether a version's program (`bin/app`, say) looks to be here: for a
    /// path, whether its first folder is. (Only the top is read: a version
    /// that's a whole folder of files can have a great many.)
    fn has(&self, program: &str) -> bool {
        match program.split_once('/') {
            None => self.files.iter().any(|f| f == program),
            Some((folder, _)) => self.folders.iter().any(|f| f == folder),
        }
    }
}

/// A file in the library folder that isn't in the library yet.
#[derive(Debug, Clone, PartialEq)]
pub struct Unknown {
    pub app: String,
    pub version: String,
    pub file: String,
}

#[derive(Debug, Default)]
pub struct Report {
    /// "PhotoCraft 0.9.0", for each version whose file is gone.
    pub missing: Vec<String>,
    /// (old name, new name) for apps found under a renamed folder.
    pub renamed: Vec<(String, String)>,
    /// Files that could be added to the library.
    pub unknown: Vec<Unknown>,
}

/// Read `<root>/<app>/versions/<version>/...`. A library folder that
/// doesn't exist yet is just empty.
pub fn scan(root: &Path) -> io::Result<Vec<DiskApp>> {
    let mut apps = Vec::new();
    for app in sorted_dirs(root)? {
        let mut versions = Vec::new();
        let versions_dir = root.join(&app).join(VERSIONS);
        for version in sorted_dirs(&versions_dir)? {
            let (mut files, mut folders) = (Vec::new(), Vec::new());
            for entry in fs::read_dir(versions_dir.join(&version))?.filter_map(|entry| entry.ok()) {
                let Ok(name) = entry.file_name().into_string() else { continue };
                if name.starts_with('.') || name.ends_with(PARTIAL) {
                    continue;
                }
                match entry.path().is_dir() {
                    true => folders.push(name),
                    false => files.push(name),
                }
            }
            files.sort();
            folders.sort();
            versions.push(DiskVersion { name: version, files, folders });
        }
        apps.push(DiskApp { name: app, versions });
    }
    Ok(apps)
}

/// Move a library from before apps had `versions` and `data` folders into
/// them: `<app>/<version>/` becomes `<app>/versions/<version>/`, with its
/// icon hidden (see `files::save_version_icon`). Anything already in its
/// new place is left alone. Returns how many versions were moved.
pub fn migrate_layout(root: &Path) -> io::Result<usize> {
    let mut moved = 0;
    for app in sorted_dirs(root)? {
        let app_dir = root.join(&app);
        for old in sorted_dirs(&app_dir)?.into_iter().filter(|name| name != VERSIONS && name != DATA) {
            let new = app_dir.join(VERSIONS).join(&old);
            if new.exists() {
                continue;
            }
            fs::create_dir_all(app_dir.join(VERSIONS))?;
            fs::rename(app_dir.join(&old), &new)?;
            if let Some((icon, hidden)) = files::old_version_icon(&new) {
                fs::rename(icon, hidden)?;
            }
            moved += 1;
        }
    }
    Ok(moved)
}

/// The names of the (non-hidden) folders in `dir`, sorted.
fn sorted_dirs(dir: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    Ok(names)
}

/// Delete partial copies (see `files::PARTIAL`), then version, `versions`
/// and app folders left empty. (A `data` folder is the app's, so it stays,
/// even empty.) Must not run while an install is in progress: its partial
/// copy would go. Returns how many things were removed.
pub fn clean_up(root: &Path) -> io::Result<usize> {
    let mut removed = 0;
    for app in sorted_dirs(root)? {
        let app_dir = root.join(&app);
        let versions_dir = app_dir.join(VERSIONS);
        removed += remove_partials(&versions_dir)?;
        removed += remove_partials(&app_dir.join(DATA))?;
        for version in sorted_dirs(&versions_dir)? {
            removed += remove_partials(&versions_dir.join(&version))?;
        }
        // `remove_dir` only removes empty folders: anything else stays.
        let empty = sorted_dirs(&versions_dir)?.into_iter().filter(|version| fs::remove_dir(versions_dir.join(version)).is_ok()).count();
        removed += empty;
        for dir in [versions_dir, app_dir] {
            if fs::remove_dir(&dir).is_ok() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// Delete the partial copies (files or folders) at the top of `dir`.
fn remove_partials(dir: &Path) -> io::Result<usize> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut removed = 0;
    for entry in entries.filter_map(|entry| entry.ok()) {
        if entry.file_name().to_string_lossy().ends_with(PARTIAL) {
            files::remove_any(&entry.path());
            removed += 1;
        }
    }
    Ok(removed)
}

/// Compare the library with what's on disk, and update the library to match
/// where that's safe: mark missing versions, follow renamed folders.
pub fn reconcile(state: &mut State, disk: &[DiskApp]) -> Report {
    let on_disk = |app: &str, version: &str, file: &str| {
        disk.iter().any(|a| a.name == app && a.versions.iter().any(|v| v.name == version && v.has(file)))
    };
    let mut report = Report::default();

    for exe in &mut state.executables {
        for v in &mut exe.versions {
            v.missing = !on_disk(&exe.display_name, &v.version_name, &v.file_name);
        }
    }

    // An app whose folder is gone, while exactly one folder the library
    // doesn't know holds all of its versions: it was renamed.
    for i in 0..state.executables.len() {
        let exe = &state.executables[i];
        let all_missing = !exe.versions.is_empty() && exe.versions.iter().all(|v| v.missing);
        if !all_missing || disk.iter().any(|a| a.name == exe.display_name) {
            continue;
        }
        let candidates: Vec<&DiskApp> = disk
            .iter()
            .filter(|a| state.app(&a.name).is_none())
            .filter(|a| exe.versions.iter().all(|v| on_disk(&a.name, &v.version_name, &v.file_name)))
            .collect();
        let [found] = candidates[..] else { continue };
        if state.check_new_name(Some(&exe.display_name), &found.name).is_err() {
            continue;
        }
        let exe = &mut state.executables[i];
        report.renamed.push((exe.display_name.clone(), found.name.clone()));
        exe.display_name = found.name.clone();
        for v in &mut exe.versions {
            v.missing = false;
        }
    }

    for exe in &state.executables {
        for v in exe.versions.iter().filter(|v| v.missing) {
            report.missing.push(format!("{} {}", exe.display_name, v.version_name));
        }
    }

    // Version folders the library doesn't know, holding a single file (and
    // nothing else: which file would be the program of one with several?).
    for app in disk {
        for v in &app.versions {
            let known = state
                .app(&app.name)
                .is_some_and(|exe| exe.versions.iter().any(|x| x.version_name == v.name && !x.missing));
            if let [file] = &v.files[..]
                && v.folders.is_empty()
                && !known
                && is_plain(&app.name)
                && is_plain(&v.name)
            {
                report.unknown.push(Unknown { app: app.name.clone(), version: v.name.clone(), file: file.clone() });
            }
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Executable, ExecutableType, Version};

    fn exe(name: &str, versions: &[&str]) -> Executable {
        serde_json::from_value(serde_json::json!({
            "displayName": name,
            "type": "appImage",
            "versions": versions.iter().map(|v| serde_json::json!({
                "versionName": v, "fileName": format!("{name}-{v}.AppImage"), "size": 1, "added": ""
            })).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    fn disk_app(name: &str, versions: &[&str]) -> DiskApp {
        DiskApp {
            name: name.into(),
            versions: versions
                .iter()
                .map(|v| DiskVersion { name: v.to_string(), files: vec![format!("{name}-{v}.AppImage")], folders: Vec::new() })
                .collect(),
        }
    }

    fn missing(state: &State) -> Vec<bool> {
        state.executables[0].versions.iter().map(|v: &Version| v.missing).collect()
    }

    #[test]
    fn in_step() {
        let mut state = State { executables: vec![exe("App", &["1.0", "2.0"])], ..Default::default() };
        let report = reconcile(&mut state, &[disk_app("App", &["1.0", "2.0"])]);
        assert!(report.missing.is_empty() && report.renamed.is_empty() && report.unknown.is_empty());
        assert_eq!(missing(&state), [false, false]);
        assert_eq!(state.executables[0].kind, ExecutableType::AppImage);
    }

    #[test]
    fn missing_versions_are_marked_not_removed() {
        let mut state = State { executables: vec![exe("App", &["1.0", "2.0"])], ..Default::default() };
        let report = reconcile(&mut state, &[disk_app("App", &["2.0"])]);
        assert_eq!(report.missing, ["App 1.0"]);
        assert_eq!(missing(&state), [true, false]);

        // The whole library folder gone (e.g. a drive not plugged in): all
        // marked missing, nothing removed, and it all comes back next time.
        let report = reconcile(&mut state, &[]);
        assert_eq!(report.missing.len(), 2);
        assert_eq!(state.executables[0].versions.len(), 2);
        reconcile(&mut state, &[disk_app("App", &["1.0", "2.0"])]);
        assert_eq!(missing(&state), [false, false]);
    }

    #[test]
    fn renamed_folder_is_followed() {
        let mut state = State { executables: vec![exe("App", &["1.0"])], ..Default::default() };
        // Renaming the folder doesn't rename the files inside it.
        let mut renamed = disk_app("App", &["1.0"]);
        renamed.name = "Renamed App".into();
        let report = reconcile(&mut state, &[renamed]);
        assert_eq!(report.renamed, [("App".to_string(), "Renamed App".to_string())]);
        assert_eq!(state.executables[0].display_name, "Renamed App");
        assert!(report.missing.is_empty() && report.unknown.is_empty());
    }

    #[test]
    fn ambiguous_rename_is_left_alone() {
        let mut state = State { executables: vec![exe("App", &["1.0"])], ..Default::default() };
        let (mut a, mut b) = (disk_app("App", &["1.0"]), disk_app("App", &["1.0"]));
        (a.name, b.name) = ("Copy A".into(), "Copy B".into());
        let disk = [a, b];
        let report = reconcile(&mut state, &disk);
        assert!(report.renamed.is_empty());
        assert_eq!(report.missing, ["App 1.0"]);
        assert_eq!(report.unknown.len(), 2);
    }

    #[test]
    fn unknown_folders_are_reported() {
        let mut state = State { executables: vec![exe("App", &["1.0"])], ..Default::default() };
        let mut cluttered = disk_app("Cluttered", &["1.0"]);
        cluttered.versions[0].files.push("README.txt".into());
        let disk = [disk_app("App", &["1.0", "2.0"]), disk_app("Other", &["3.1"]), cluttered];
        let report = reconcile(&mut state, &disk);
        let unknown: Vec<String> = report.unknown.iter().map(|u| format!("{}/{}/{}", u.app, u.version, u.file)).collect();
        // A folder with more than one file is ambiguous, so it's not offered.
        assert_eq!(unknown, ["App/2.0/App-2.0.AppImage", "Other/3.1/Other-3.1.AppImage"]);
    }

    #[test]
    fn folder_versions_are_found_by_their_first_folder() {
        let mut state = State { executables: vec![exe("Tool", &["1.0"])], ..Default::default() };
        state.executables[0].versions[0].file_name = "bin/tool".into();
        let disk = DiskApp {
            name: "Tool".into(),
            versions: vec![DiskVersion { name: "1.0".into(), files: vec!["README".into()], folders: vec!["bin".into(), "lib".into()] }],
        };
        let report = reconcile(&mut state, &[disk]);
        assert!(report.missing.is_empty() && report.unknown.is_empty());
    }

    #[test]
    fn old_layout_is_moved_into_versions() {
        let root = std::env::temp_dir().join(format!("entwine-migrate-{}", std::process::id()));
        let write = |path: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        };
        write("App/icon.png"); // chosen for the app: stays
        write("App/1.0/App-1.0.AppImage");
        write("App/1.0/icon.svg");
        write("App/2.0/App-2.0.AppImage");
        write("New/versions/1.0/New-1.0.AppImage");
        write("New/data/db");

        assert_eq!(migrate_layout(&root).unwrap(), 2);
        assert!(root.join("App/icon.png").exists());
        assert!(root.join("App/versions/1.0/App-1.0.AppImage").exists());
        assert!(root.join("App/versions/1.0/.icon.svg").exists(), "the version's icon is hidden");
        assert!(root.join("App/versions/2.0/App-2.0.AppImage").exists());
        assert!(root.join("New/data/db").exists(), "the new layout is left as it is");
        assert_eq!(migrate_layout(&root).unwrap(), 0, "and it's only done once");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn scan_and_clean_up_on_disk() {
        let root = std::env::temp_dir().join(format!("entwine-sync-{}", std::process::id()));
        let write = |path: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        };
        write("App/versions/1.0/App-1.0.AppImage");
        write("App/versions/1.0/.icon.png");
        write("App/versions/2.0/App-2.0.AppImage.entwine-part"); // a crashed install
        write("App/data/storage.entwine-part/half"); // a crashed copy of a folder
        write("App/data/notes.part"); // the app's own: never touched
        fs::create_dir_all(root.join("Empty/versions/1.0")).unwrap();

        // The partial file, 2.0/, the partial folder, Empty/versions/1.0/, Empty/versions/, Empty/
        assert_eq!(clean_up(&root).unwrap(), 6);
        let disk = scan(&root).unwrap();
        assert_eq!(disk.len(), 1);
        assert_eq!(disk[0].name, "App");
        assert_eq!(disk[0].versions.len(), 1);
        assert_eq!(disk[0].versions[0].files, ["App-1.0.AppImage"]);
        assert!(root.join("App/versions/1.0/.icon.png").exists(), "only leftovers are deleted");
        assert!(root.join("App/data/notes.part").exists(), "only Entwine's own leftovers");

        assert!(scan(&root.join("does-not-exist")).unwrap().is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}
