//! Keeping the library folder and `entwine.json` in step.
//!
//! The two can't be changed together atomically, so instead:
//! - each change is ordered so a crash leaves extra files behind, never a
//!   library entry pointing at files that aren't there (files first when
//!   adding, `entwine.json` first when removing);
//! - this module compares them (at startup, and from "Rescan Library
//!   Folder") and repairs what it safely can:
//!   - leftover partial copies and empty folders are deleted
//!     (nothing else is ever deleted here);
//!   - versions whose files are gone are marked missing;
//!   - an app whose folder was renamed outside Entwine is followed;
//!   - folders the library doesn't know about are reported, so the user can
//!     choose to add them.

use std::fs;
use std::io;
use std::path::Path;

use crate::files::{self, PARTIAL};
use crate::state::{CORE, DATA, State, VERSIONS, is_plain};

/// An app folder in the library folder, as found on disk.
#[derive(Debug, Clone)]
pub struct DiskApp {
    pub name: String,
    pub versions: Vec<DiskVersion>,
}

/// A version folder, and what's at the top of its `core` folder: the files
/// that could be its program (not partial copies or hidden files), and
/// folders.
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
    /// (app, version), for each version whose file is gone.
    pub missing: Vec<(String, String)>,
    /// (old name, new name) for apps found under a renamed folder.
    pub renamed: Vec<(String, String)>,
    /// Files that could be added to the library.
    pub unknown: Vec<Unknown>,
}

/// Read `<root>/<app>/versions/<version>/core/...`. A library folder that
/// doesn't exist yet is just empty, and so is a version without `core`.
pub fn scan(root: &Path) -> io::Result<Vec<DiskApp>> {
    sorted_dirs(root)?.into_iter().map(|app| scan_app(&root.join(&app), &app)).collect()
}

/// Read one app's folder (`app_dir`, holding `versions/<version>/core/...`),
/// as the app named `name`. A folder that doesn't exist has no versions.
pub fn scan_app(app_dir: &Path, name: &str) -> io::Result<DiskApp> {
    let mut versions = Vec::new();
    let versions_dir = app_dir.join(VERSIONS);
    for version in sorted_dirs(&versions_dir)? {
        let (mut files, mut folders) = (Vec::new(), Vec::new());
        for entry in read_dir(&versions_dir.join(&version).join(CORE))?.filter_map(|entry| entry.ok()) {
            let Ok(entry_name) = entry.file_name().into_string() else { continue };
            if entry_name.starts_with('.') || entry_name.ends_with(PARTIAL) {
                continue;
            }
            match entry.path().is_dir() {
                true => folders.push(entry_name),
                false => files.push(entry_name),
            }
        }
        files.sort();
        folders.sort();
        versions.push(DiskVersion { name: version, files, folders });
    }
    Ok(DiskApp { name: name.to_string(), versions })
}

/// `fs::read_dir`, but a folder that doesn't exist is just empty.
fn read_dir(dir: &Path) -> io::Result<impl Iterator<Item = io::Result<fs::DirEntry>>> {
    match fs::read_dir(dir) {
        Ok(entries) => Ok(Some(entries).into_iter().flatten()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None.into_iter().flatten()),
        Err(e) => Err(e),
    }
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

/// Delete partial copies (see `files::PARTIAL`: they're only ever made in
/// a version's `core` folder or the `data` folder), then `core`, version,
/// `versions` and app folders left empty. (A `data` folder is the app's,
/// so it stays, even empty.) Must not run while an install is in progress:
/// its partial copy would go. Returns how many things were removed.
pub fn clean_up(root: &Path) -> io::Result<usize> {
    let mut removed = 0;
    for app in sorted_dirs(root)? {
        removed += clean_up_app(&root.join(&app))?;
    }
    Ok(removed)
}

/// `clean_up`, for one app's folder.
pub fn clean_up_app(app_dir: &Path) -> io::Result<usize> {
    // `remove_dir` only removes empty folders: anything else stays.
    let remove_if_empty = |dir: &Path| fs::remove_dir(dir).is_ok() as usize;
    let mut removed = 0;
    let versions_dir = app_dir.join(VERSIONS);
    removed += remove_partials(&app_dir.join(DATA))?;
    for version in sorted_dirs(&versions_dir)? {
        let version_dir = versions_dir.join(&version);
        removed += remove_partials(&version_dir.join(CORE))?;
        removed += remove_if_empty(&version_dir.join(CORE));
        removed += remove_if_empty(&version_dir);
    }
    removed += remove_if_empty(&versions_dir);
    removed += remove_if_empty(app_dir);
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
    let on_disk = |name: &str, version: &str, file: &str| {
        disk.iter().any(|a| a.name == name && a.versions.iter().any(|v| v.name == version && v.has(file)))
    };
    let mut report = Report::default();

    for app in &mut state.apps {
        for v in &mut app.versions {
            v.missing = !on_disk(&app.name, &v.version_name, &v.file_name);
        }
    }

    // An app whose folder is gone, while exactly one folder the library
    // doesn't know holds all of its versions: it was renamed. (Only in the
    // library folder: an app kept elsewhere is only looked for there.)
    for i in 0..state.apps.len() {
        let app = &state.apps[i];
        let all_missing = !app.versions.is_empty() && app.versions.iter().all(|v| v.missing);
        if app.overrides.library_location.is_some() {
            continue;
        }
        if !all_missing || disk.iter().any(|a| a.name == app.name) {
            continue;
        }
        let candidates: Vec<&DiskApp> = disk
            .iter()
            .filter(|a| state.app(&a.name).is_none())
            .filter(|a| app.versions.iter().all(|v| on_disk(&a.name, &v.version_name, &v.file_name)))
            .collect();
        let [found] = candidates[..] else { continue };
        if state.check_new_name(Some(&app.name), &found.name).is_err() {
            continue;
        }
        let app = &mut state.apps[i];
        report.renamed.push((app.name.clone(), found.name.clone()));
        app.name = found.name.clone();
        for v in &mut app.versions {
            v.missing = false;
        }
    }

    for app in &state.apps {
        for v in app.versions.iter().filter(|v| v.missing) {
            report.missing.push((app.name.clone(), v.version_name.clone()));
        }
    }

    // Version folders the library doesn't know, holding a single file (and
    // nothing else: which file would be the program of one with several?).
    for found in disk {
        for v in &found.versions {
            let known = state
                .app(&found.name)
                .is_some_and(|app| app.versions.iter().any(|x| x.version_name == v.name && !x.missing));
            if let [file] = &v.files[..]
                && v.folders.is_empty()
                && !known
                && is_plain(&found.name)
                && is_plain(&v.name)
            {
                report.unknown.push(Unknown { app: found.name.clone(), version: v.name.clone(), file: file.clone() });
            }
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{App, AppType, Version};

    fn sample(name: &str, versions: &[&str]) -> App {
        serde_json::from_value(serde_json::json!({
            "name": name,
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
        state.apps[0].versions.iter().map(|v: &Version| v.missing).collect()
    }

    #[test]
    fn in_step() {
        let mut state = State { apps: vec![sample("App", &["1.0", "2.0"])], ..Default::default() };
        let report = reconcile(&mut state, &[disk_app("App", &["1.0", "2.0"])]);
        assert!(report.missing.is_empty() && report.renamed.is_empty() && report.unknown.is_empty());
        assert_eq!(missing(&state), [false, false]);
        assert_eq!(state.apps[0].kind, AppType::AppImage);
    }

    #[test]
    fn missing_versions_are_marked_not_removed() {
        let mut state = State { apps: vec![sample("App", &["1.0", "2.0"])], ..Default::default() };
        let report = reconcile(&mut state, &[disk_app("App", &["2.0"])]);
        assert_eq!(report.missing, [("App".to_string(), "1.0".to_string())]);
        assert_eq!(missing(&state), [true, false]);

        // The whole library folder gone (e.g. a drive not plugged in): all
        // marked missing, nothing removed, and it all comes back next time.
        let report = reconcile(&mut state, &[]);
        assert_eq!(report.missing.len(), 2);
        assert_eq!(state.apps[0].versions.len(), 2);
        reconcile(&mut state, &[disk_app("App", &["1.0", "2.0"])]);
        assert_eq!(missing(&state), [false, false]);
    }

    #[test]
    fn renamed_folder_is_followed() {
        let mut state = State { apps: vec![sample("App", &["1.0"])], ..Default::default() };
        // Renaming the folder doesn't rename the files inside it.
        let mut renamed = disk_app("App", &["1.0"]);
        renamed.name = "Renamed App".into();
        let report = reconcile(&mut state, &[renamed]);
        assert_eq!(report.renamed, [("App".to_string(), "Renamed App".to_string())]);
        assert_eq!(state.apps[0].name, "Renamed App");
        assert!(report.missing.is_empty() && report.unknown.is_empty());
    }

    #[test]
    fn an_app_kept_elsewhere_is_never_found_renamed() {
        let mut state = State { apps: vec![sample("App", &["1.0"])], ..Default::default() };
        state.apps[0].overrides.library_location = Some("/mnt/no-such-drive".into());
        // Its drive isn't connected; a copy in the library folder isn't it.
        let mut copy = disk_app("App", &["1.0"]);
        copy.name = "Old Copy".into();
        let report = reconcile(&mut state, &[copy]);
        assert!(report.renamed.is_empty());
        assert_eq!(state.apps[0].name, "App");
        assert_eq!(missing(&state), [true]);
    }

    #[test]
    fn one_apps_folder_is_read_and_cleaned_on_its_own() {
        let dir = std::env::temp_dir().join(format!("entwine-one-app-{}", std::process::id()));
        let app = dir.join("App");
        fs::create_dir_all(app.join("versions/1.0/core")).unwrap();
        fs::write(app.join("versions/1.0/core/App.AppImage"), "x").unwrap();
        fs::write(app.join("versions/1.0/core/App2.AppImage.entwine-part"), "x").unwrap();
        fs::write(dir.join("someone-elses.txt"), "x").unwrap();
        assert_eq!(clean_up_app(&app).unwrap(), 1, "just the partial copy");
        let read = scan_app(&app, "App").unwrap();
        assert_eq!(read.versions[0].files, ["App.AppImage"]);
        assert!(dir.join("someone-elses.txt").exists(), "nothing beside it is touched");
        // Not there: no versions, and nothing to clean.
        assert!(scan_app(&dir.join("Gone"), "Gone").unwrap().versions.is_empty());
        assert_eq!(clean_up_app(&dir.join("Gone")).unwrap(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ambiguous_rename_is_left_alone() {
        let mut state = State { apps: vec![sample("App", &["1.0"])], ..Default::default() };
        let (mut a, mut b) = (disk_app("App", &["1.0"]), disk_app("App", &["1.0"]));
        (a.name, b.name) = ("Copy A".into(), "Copy B".into());
        let disk = [a, b];
        let report = reconcile(&mut state, &disk);
        assert!(report.renamed.is_empty());
        assert_eq!(report.missing, [("App".to_string(), "1.0".to_string())]);
        assert_eq!(report.unknown.len(), 2);
    }

    #[test]
    fn unknown_folders_are_reported() {
        let mut state = State { apps: vec![sample("App", &["1.0"])], ..Default::default() };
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
        let mut state = State { apps: vec![sample("Tool", &["1.0"])], ..Default::default() };
        state.apps[0].versions[0].file_name = "bin/tool".into();
        let disk = DiskApp {
            name: "Tool".into(),
            versions: vec![DiskVersion { name: "1.0".into(), files: vec!["README".into()], folders: vec!["bin".into(), "lib".into()] }],
        };
        let report = reconcile(&mut state, &[disk]);
        assert!(report.missing.is_empty() && report.unknown.is_empty());
    }

    #[test]
    fn scan_and_clean_up_on_disk() {
        let root = std::env::temp_dir().join(format!("entwine-sync-{}", std::process::id()));
        let write = |path: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        };
        write("App/versions/1.0/core/App-1.0.AppImage");
        write("App/versions/1.0/core/lib/libapp.so");
        write("App/versions/1.0/assets/icon.png");
        write("App/versions/2.0/core/App-2.0.AppImage.entwine-part"); // a crashed install
        write("App/data/storage.entwine-part/half"); // a crashed copy of a folder
        write("App/data/notes.part"); // the app's own: never touched
        write("Gone/versions/1.0/assets/icon.png"); // its files were deleted by hand
        fs::create_dir_all(root.join("Empty/versions/1.0/core")).unwrap();

        // The partial file, 2.0/core/, 2.0/, the partial folder, and all of Empty (4)
        assert_eq!(clean_up(&root).unwrap(), 8);
        let disk = scan(&root).unwrap();
        assert_eq!(disk.iter().map(|app| app.name.as_str()).collect::<Vec<_>>(), ["App", "Gone"]);
        assert_eq!(disk[0].versions.len(), 1);
        assert_eq!(disk[0].versions[0].files, ["App-1.0.AppImage"], "only what's in core");
        assert_eq!(disk[0].versions[0].folders, ["lib"]);
        assert!(root.join("App/versions/1.0/assets/icon.png").exists(), "only leftovers are deleted");
        assert!(disk[1].versions[0].files.is_empty() && disk[1].versions[0].folders.is_empty(), "no core is just empty");
        assert!(root.join("App/data/notes.part").exists(), "only Entwine's own leftovers");

        assert!(scan(&root.join("does-not-exist")).unwrap().is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}
