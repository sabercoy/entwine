//! What can be done to the library, apart from how it's shown. Each
//! function makes one change (to the state, and to whatever files on disk
//! go with it), saves it, and says how it went. The window and the command
//! line both go through these, so the two always behave the same.

use std::cell::{Cell, RefCell};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::adding::{Addition, Place};
use crate::files::Item;
use crate::inspect::Inspection;
use crate::releases::{self, Found, Release};
use crate::state::{self, CORE, AddAction, LibraryLayout, Outcome, Plan, RunIn, State, Target, AutoUpdate, VERSIONS, VersionLimit};
use crate::sync::{self, Unknown};
use crate::widgets::home_relative;
use crate::{files, inspect};

/// The library, for changes that take a while: they let go of it while
/// they wait (for a copy or a download), so it can change meanwhile (in
/// the window, say). Cheap to clone: clones share the same library.
#[derive(Clone, Default)]
pub struct Store {
    pub state: Rc<RefCell<State>>,
    /// How many installs (and moves) are running: see [`Installing`].
    pub installing: Rc<Cell<usize>>,
    /// The apps launched from here that are still running, by name (once
    /// for each time). Not ones started some other way.
    pub running: Rc<RefCell<Vec<String>>>,
}

/// Counts as a running install for as long as it exists. Rust drops it
/// (calling `drop` below) when it goes out of scope, however the install
/// ends — finished, failed or returned early — so the count can't get
/// stuck. While any is running, a rescan leaves partial copies alone.
pub struct Installing(Rc<Cell<usize>>);

impl Installing {
    pub fn start(count: &Rc<Cell<usize>>) -> Self {
        count.set(count.get() + 1);
        Installing(count.clone())
    }
}

impl Drop for Installing {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// How a change went, for showing however suits: toasts in the window,
/// or lines on a terminal.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Done {
    /// What was done, e.g. `Removed “Foo”`.
    pub message: String,
    /// What went wrong along the way, though the change itself was made
    /// (a folder that couldn't be moved to the Trash, say).
    pub problems: Vec<String>,
}

impl Done {
    fn new(message: impl Into<String>) -> Done {
        Done { message: message.into(), problems: Vec::new() }
    }

    /// Save the state, noting it if that fails.
    fn saved(mut self, state: &State) -> Done {
        if let Err(e) = state.save() {
            self.problems.push(format!("Couldn't save changes to {}: {e}", state::file_path().display()));
        }
        self
    }

    /// Move a folder to the Trash, and say so (or that it couldn't be).
    fn trash(&mut self, folder: &std::path::Path) {
        match files::trash(folder) {
            Ok(()) => self.message += "; its folder is in the Trash",
            Err(e) => self.problems.push(format!("Couldn't move {} to Trash: {}", folder.display(), e.message())),
        }
    }
}

/// Remove an app from the library, and move its folder (all its versions,
/// and its data) to the Trash.
pub fn remove_app(state: &mut State, name: &str) -> Result<Done, String> {
    if state.app(name).is_none() {
        return Err(not_in_library(name));
    }
    let folder = state.remove_app(name).ok_or("Its folder name isn't safe to remove")?;
    let mut done = Done::new(format!("Removed “{name}”"));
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
    // Found first: once its last version goes, so does the app, and with
    // it where it's kept.
    let app_folder = state.app_folder(name);
    let folder = state.remove_version(name, version)?;
    let last = state.app(name).is_none();
    let mut done = Done::new(match last {
        true => format!("Removed {name} {version}, its last version, so “{name}” is no longer in the library"),
        false => format!("Removed {name} {version}"),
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
    let new = state.rename_app(name, new_name)?;
    if new == name {
        return Ok((new, Done::new(format!("“{name}” already has that name"))));
    }
    let done = Done::new(format!("Renamed “{name}” to “{new}”"));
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
            Done::new(format!("Pinned {name} {version}: it's the version that runs, even once newer ones are added"))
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
}

/// Compare the library folders with the library, repair what's safe, and
/// report the rest (see `sync`). The window does this when it opens, and
/// a command before it starts. `installing`: whether anything is being
/// installed, in which case partial copies are left alone (an install's
/// own looks just like one left over from a crash).
pub fn rescan(state: &mut State, installing: bool) -> Scanned {
    let mut scanned = Scanned::default();
    let root = state.defaults.library_location.clone();
    if !installing && let Err(e) = sync::clean_up(&root) {
        eprintln!("Couldn't clean up {}: {e}", root.display());
    }
    let mut disk = match sync::scan(&root) {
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
            scanned.notes.push(format!("{name} isn't available: {}", state::unavailable(location)));
            continue;
        }
        let Some(folder) = folder else { continue };
        if !installing && let Err(e) = sync::clean_up_app(folder) {
            eprintln!("Couldn't clean up {}: {e}", folder.display());
        }
        match sync::scan_app(folder, name) {
            Ok(app) => disk.push(app),
            Err(e) => scanned.notes.push(format!("Couldn't read {}: {e}", folder.display())),
        }
    }

    let report = sync::reconcile(state, &disk);
    for (old, new) in &report.renamed {
        scanned.notes.push(format!("“{old}” was renamed to “{new}” in the library folder; the library follows it"));
    }
    if !report.renamed.is_empty()
        && let Err(e) = state.save()
    {
        scanned.notes.push(format!("Couldn't save changes to {}: {e}", state::file_path().display()));
    }
    // Their versions are missing too (so they can't be launched), but that
    // they're unavailable says why.
    scanned.missing = report.missing;
    scanned.missing.retain(|(app, _)| !elsewhere.iter().any(|(name, location, _)| name == app && !location.is_dir()));
    scanned.unknown = report.unknown;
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
        [(app, version)] => Some(format!("{app} {version} is missing: its file isn't in its folder")),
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

/// What adding a file or folder should do, where the Add to Library
/// form would ask: anything left `None` is what the form suggests.
#[derive(Debug, Default)]
pub struct AddChoices {
    pub target: Target,
    /// For a folder with several programs: which one is the app's.
    pub program: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub source_url: Option<String>,
    pub asset_pattern: Option<String>,
    /// Where things beside the program (or in its folder) go, by name.
    pub places: Vec<(String, Place)>,
    pub action: Option<AddAction>,
}

/// Adding a file or folder, worked out (see [`plan_add`]), for `install`.
pub struct AddPlan {
    pub addition: Addition,
    pub info: Inspection,
    pub plan: Plan,
    pub items: Vec<Item>,
    pub action: AddAction,
}

/// Work out adding a file or folder to the library, as the Add to Library
/// form does with what it suggests, and `choices` in place of what's typed
/// into it. Nothing changes yet: `Err` says why it can't be added.
pub fn plan_add(state: &State, path: &Path, choices: AddChoices) -> Result<AddPlan, String> {
    let shown = path.display();
    let addition = match Addition::new(path) {
        Ok(Some(addition)) => addition,
        Ok(None) if path.is_dir() => return Err(format!("There's no program in {shown}")),
        Ok(None) => return Err(format!("{shown} isn't a program")),
        Err(e) => return Err(format!("Couldn't read {shown}: {e}")),
    };
    let program = match choices.program {
        Some(program) if addition.programs.contains(&program) => program,
        Some(program) => {
            let programs = addition.programs.join(", ");
            return Err(format!("{shown} has no program “{program}”; it has: {programs}"));
        }
        None => addition.programs[0].clone(),
    };
    let info = addition.program(&program).map_err(|e| format!("Couldn't read {shown}: {e}"))?;

    let mut details = state.details(&info, &choices.target);
    if let Some(name) = choices.name {
        details.name = state::check_folder_name(&name).map_err(|e| format!("Name: {e}"))?;
    }
    if let Some(version) = choices.version {
        details.version = state::check_folder_name(&version).map_err(|e| format!("Version: {e}"))?;
    }
    // Any page of a GitHub repository means the repository.
    if let Some(url) = choices.source_url {
        details.source_url = Some(inspect::github_repo(&url).unwrap_or(url));
    }
    if choices.asset_pattern.is_some() {
        details.asset_pattern = choices.asset_pattern;
    }

    let mut places: Vec<Place> = addition.extras.iter().map(|extra| extra.suggested).collect();
    for (name, place) in choices.places {
        let i = addition.extras.iter().position(|extra| extra.name == name).ok_or_else(|| match addition.extras.len() {
            0 => format!("Nothing else comes with {shown}, so there's no “{name}”"),
            _ => format!(
                "There's no “{name}” with {shown}; there's: {}",
                addition.extras.iter().map(|extra| extra.name.as_str()).collect::<Vec<_>>().join(", ")
            ),
        })?;
        places[i] = place;
    }
    let places = addition.places(&program, &places);
    // A new app with files coming along into its data folder will look
    // for them in the folder it's started in.
    if choices.target == Target::NewApp && places.contains(&Place::Data) && details.run_in.is_none_or(|r| r == RunIn::Home) {
        details.run_in = Some(RunIn::Data);
    }

    let plan = state.plan_with(&info, &details, &choices.target).ok_or_else(|| format!("{shown} isn't a program"))?;
    if let Some(why) = refused(&plan.outcome, &plan.entry.name, &plan.version().version_name) {
        return Err(why);
    }
    let clashes = addition.clashes(&program, &places, &plan.data_folder());
    if !clashes.is_empty() {
        let names = clashes.iter().map(|name| format!("“{name}”")).collect::<Vec<_>>().join(", ");
        return Err(format!("The app's data folder already has {names}: leave it where it is, or move what's in the data folder out of the way first"));
    }
    let items = addition.items(&program, &places, &plan.core_folder(), &plan.data_folder());
    let action = choices.action.unwrap_or(state.add_action);
    Ok(AddPlan { addition, info, plan, items, action })
}

/// Why adding `name` `version` can't go ahead, for an outcome that stops
/// it. `None`: it can.
pub fn refused(outcome: &Outcome, name: &str, version: &str) -> Option<String> {
    Some(match outcome {
        Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. } => return None,
        // The same version name, or the same file under another.
        Outcome::AlreadyKnown => format!("“{name}” already has a version {version}, or this same file"),
        Outcome::BelongsTo { app } => {
            format!("“{app}” is already in the library, and this is a version of it: add it as a new version of “{app}”")
        }
        Outcome::DifferentApp { other: Some(other) } => {
            format!("This is “{other}”, not “{name}”: add it as a new version of “{other}” instead")
        }
        Outcome::DifferentApp { other: None } => {
            format!("This isn't a version of “{name}”: its app ID or where it's released is different")
        }
        Outcome::DifferentType { file, app } => {
            format!("This is {}, but “{name}” is {}, so it isn't a version of it", file.in_sentence(), app.in_sentence())
        }
        Outcome::AppGone => format!("“{name}” is no longer in the library"),
        Outcome::AtLimit { limit, pinned } => {
            let why = match pinned {
                Some(pinned) => format!("{pinned} is pinned and is the oldest"),
                None => format!("{version} is older than all of them"),
            };
            format!("“{name}” already has {limit} versions (its limit) and {why}: raise its version limit, or remove a version first")
        }
        Outcome::NameTaken => {
            format!("A different app named “{name}” is already in the library: choose another name, or add this as a version of it")
        }
    })
}

/// Copy or move a planned program (and `items`: everything that goes with
/// it, the program included) into the library, and record it there: the
/// part of adding that's the same for a file added and for an update.
/// `status` hears how it's going. `Err`: the files couldn't be copied or
/// moved. Otherwise the outcome, which may still be that it wasn't added
/// (the library changed while it was being copied).
pub async fn install(store: &Store, info: &Inspection, plan: Plan, items: &[Item], action: AddAction, status: impl Fn(&str)) -> Result<(Outcome, Done), String> {
    let _installing = Installing::start(&store.installing);
    let name = plan.entry.name.clone();
    let version = plan.version().version_name.clone();
    let verb = match action {
        AddAction::Copy => "Copying",
        AddAction::Move => "Moving",
    };
    let version_folder = plan.version_folder();
    status(&format!("{verb} to {}…", version_folder.display()));
    let progress = |fraction: f64| status(&format!("{verb}… {:.0}%", fraction * 100.0));
    let program = plan.entry.executable.then_some(plan.destination.as_path());
    // An app's own location that isn't there is never made: that would put
    // it on this computer's drive in place of one that isn't connected.
    let location = plan.location();
    if location != store.state.borrow().defaults.library_location && !location.is_dir() {
        return Err(format!("{verb} failed: {}", state::unavailable(&location)));
    }
    files::install(items, action, program, progress, &gio::Cancellable::new()).await.map_err(|e| format!("{verb} failed: {e}"))?;
    let committed = store.state.borrow_mut().commit_plan(plan);
    let added = matches!(committed.outcome, Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. });

    // Keep each version's icon in its own folder, so switching versions
    // never means re-reading or replacing an icon.
    if added
        && let Some(icon) = &info.meta.icon
        && let Err(e) = files::save_version_icon(&version_folder, &icon.0)
    {
        eprintln!("Couldn't save the icon for {name} {version}: {e}");
    }

    let mut done = Done::new(match &committed.outcome {
        Outcome::NewApp => format!("Added “{name}” {version} to library"),
        Outcome::Active => format!("Added version {version} of “{name}”, now the active version"),
        Outcome::NotActive { active } => {
            let pinned = store.state.borrow().app(&name).and_then(|app| app.pinned_version.clone());
            let why = if pinned.as_ref() == Some(active) { "it's pinned" } else { "it's newer" };
            format!("Added version {version} of “{name}” · {active} is still the active version ({why})")
        }
        Outcome::AlreadyKnown => format!("Already in library: “{name}” {version}"),
        // Only if the library changed while it was being copied: then the
        // copy just made has been retired to the Trash again.
        outcome => format!("Not added: {}", refused(outcome, &name, &version).unwrap_or_default()),
    });
    // Versions the version limit removed go to the Trash, not straight to deletion.
    let mut trashed = Vec::new();
    for folder in &committed.retired {
        match files::trash(folder) {
            Ok(()) => trashed.push(folder.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            Err(e) => done.problems.push(format!("Couldn't move {} to Trash: {}", folder.display(), e.message())),
        }
    }
    if !trashed.is_empty() {
        done.message += &format!(" · moved {} to Trash", trashed.join(", "));
    }
    let done = done.saved(&store.state.borrow());
    Ok((committed.outcome, done))
}

/// Look up an app's latest release on GitHub (its details, not its file),
/// and compare it with what's installed.
pub async fn check_update(store: &Store, name: &str) -> Result<Found, String> {
    let source = {
        let state = store.state.borrow();
        releases::Source::of(state.app(name).ok_or_else(|| not_in_library(name))?)?
    };
    let release = releases::latest(&source).await?;
    // So a scheduled update knows when it's next due.
    {
        let mut state = store.state.borrow_mut();
        if let Some(app) = state.app_mut(name) {
            app.last_checked = Some(state::timestamp_now());
        }
        if let Err(e) = state.save() {
            eprintln!("Couldn't save changes to {}: {e}", state::file_path().display());
        }
    }
    hash_installed(store, name, &release).await;
    let state = store.state.borrow();
    let app = state.app(name).ok_or("It's no longer in the library")?;
    Ok(releases::decide(release, app))
}

/// Work out (and save) the SHA-256 of installed files that don't have one
/// yet, if comparing them with `release` needs it. Only ever once per
/// file: added files don't get one until the first check.
async fn hash_installed(store: &Store, name: &str, release: &Release) {
    let to_hash: Vec<(String, PathBuf)> = {
        let state = store.state.borrow();
        let Some(app) = state.app(name).filter(|app| releases::needs_hashing(release, app)) else { return };
        app.versions
            .iter()
            .filter(|v| v.sha256.is_none() && !v.missing)
            .filter_map(|v| Some((v.version_name.clone(), state.version_file(name, v)?)))
            .collect()
    };
    for (version, path) in to_hash {
        match files::sha256(&path).await {
            Ok(sha256) => {
                let mut state = store.state.borrow_mut();
                if let Some(v) = state.app_mut(name).and_then(|app| app.versions.iter_mut().find(|v| v.version_name == version)) {
                    v.sha256 = Some(sha256);
                }
                if let Err(e) = state.save() {
                    eprintln!("Couldn't save changes to {}: {e}", state::file_path().display());
                }
            }
            Err(e) => eprintln!("Couldn't read {}: {e}", path.display()),
        }
    }
}

/// An update installed (see [`install_update`]).
pub struct Updated {
    /// The version it went in under.
    pub version: String,
    /// `Active`, or `NotActive` (the pinned version still runs).
    pub outcome: Outcome,
    pub done: Done,
}

/// Download a release and add it to the library as a new version of its
/// app (moved, not copied: the download is only a temporary file).
/// `status` hears how it's going.
pub async fn install_update(store: &Store, name: &str, release: &Release, status: impl Fn(&str)) -> Result<Updated, String> {
    status("Downloading…");
    let progress = |fraction: f64| status(&format!("Downloading… {:.0}%", fraction * 100.0));
    let path = releases::download(release, progress).await.map_err(|why| format!("Couldn't download {}: {why}", release.version))?;
    let result = install_download(store, name, release, &path, &status).await;
    let _ = std::fs::remove_file(&path); // still there if it wasn't installed
    result
}

async fn install_download(store: &Store, name: &str, release: &Release, path: &Path, status: &impl Fn(&str)) -> Result<Updated, String> {
    status("Checking the download…");
    let sha256 = files::sha256(path).await.map_err(|e| format!("Couldn't read the download: {e}"))?;
    if release.sha256.as_ref().is_some_and(|expected| *expected != sha256) {
        return Err("The download was damaged (it doesn't match GitHub's checksum); try again".into());
    }
    let mut info = inspect::inspect(path).map_err(|e| format!("Couldn't read the download: {e}"))?;
    // Named after the release's tag (not whatever the file says), like
    // every version that came from a release.
    let version = {
        let state = store.state.borrow();
        releases::version_name(release, state.app(name).ok_or("It's no longer in the library")?)
    };
    info.meta.version = Some(version.clone());
    let mut plan = store.state.borrow().plan_update(&info, name).ok_or("The downloaded file isn't a program")?;
    // So later checks know this file without reading it again.
    plan.entry.versions[0].sha256 = Some(sha256);
    plan.entry.versions[0].asset_id = Some(release.asset_id);
    match &plan.outcome {
        Outcome::DifferentApp { .. } | Outcome::DifferentType { .. } | Outcome::BelongsTo { .. } | Outcome::NameTaken => {
            return Err("The downloaded file seems to be a different app".into());
        }
        Outcome::AppGone => return Err("It's no longer in the library".into()),
        Outcome::AlreadyKnown => {
            return Ok(Updated { version: version.clone(), outcome: Outcome::AlreadyKnown, done: Done::new(format!("“{name}” {version} is already in the library")) });
        }
        Outcome::AtLimit { .. } => {
            let state = store.state.borrow();
            let why = state.app(name).and_then(|app| state.update_blocked(app));
            return Err(why.unwrap_or_else(|| "The version limit is reached".into()));
        }
        Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. } => {}
    }
    let items = [Item { from: info.path.clone(), to: plan.destination.clone() }];
    let (outcome, done) = install(store, &info, plan, &items, AddAction::Move, status).await?;
    match outcome {
        Outcome::Active | Outcome::NotActive { .. } => Ok(Updated { version, outcome, done }),
        _ => Err(done.message),
    }
}

/// Whether a scheduled update should check this app now: its Auto
/// update is on, its releases can be checked, a newer version would have
/// room, and it was last checked long enough ago. (A little under an hour
/// or a day: the timer that runs it isn't to the minute.)
pub fn due(state: &State, app: &crate::state::App) -> bool {
    let every = match state.auto_update(app) {
        AutoUpdate::Off => return false,
        AutoUpdate::Hourly => std::time::Duration::from_secs(45 * 60),
        AutoUpdate::Daily => std::time::Duration::from_secs(23 * 60 * 60),
    };
    if releases::Source::of(app).is_err() || state.update_blocked(app).is_some() {
        return false;
    }
    app.last_checked.as_deref().and_then(state::time_since).is_none_or(|since| since >= every)
}

/// Check an app for an update, and install it if there is one. Returns
/// how it went, and the version installed, if one was.
pub async fn update(store: &Store, name: &str, status: impl Fn(&str)) -> Result<(Done, Option<String>), String> {
    status("Checking for its latest release…");
    let release = match check_update(store, name).await? {
        Found::UpToDate(version) => return Ok((Done::new(format!("“{name}” is up to date: {version} is the latest release")), None)),
        Found::Newer(release) => release,
    };
    {
        let state = store.state.borrow();
        if let Some(why) = state.app(name).and_then(|app| state.update_blocked(app)) {
            return Err(format!("{} is available, but can't be installed: {why}", release.version));
        }
    }
    let updated = install_update(store, name, &release, status).await?;
    let mut done = updated.done;
    if let Outcome::Active = updated.outcome {
        done.message = format!("Updated “{name}” to {}", updated.version);
    }
    let installed = matches!(updated.outcome, Outcome::Active | Outcome::NotActive { .. }).then_some(updated.version);
    Ok((done, installed))
}

/// Why apps can't be moved somewhere: a heading, and why.
#[derive(Debug)]
pub struct CantMove {
    pub heading: &'static str,
    pub why: String,
}

/// Whether the apps named can be moved into `to`. `Ok(Some(..))`: they
/// can, but programs can't run from there, which the user should know
/// before deciding to.
pub fn check_move(store: &Store, names: &[String], to: &Path) -> Result<Option<String>, CantMove> {
    let cant = |why: String| CantMove { heading: "Can't Move There", why };
    move_problem(store, names, to).map_err(cant)?;
    let warning = match files::can_run_programs(to) {
        Err(e) => return Err(cant(format!("Nothing can be saved in {}: {e}", home_relative(to)))),
        Ok(false) => Some(format!(
            "The drive {} is on doesn't allow programs to run from it. That's usual for a drive formatted for \
             Windows (exFAT or NTFS), or one set up with “noexec”. Apps there won't launch.",
            home_relative(to)
        )),
        Ok(true) => None,
    };
    // Room for whatever has to be copied (a move on the same drive needs none).
    let state = store.state.borrow();
    let needed: u64 = names
        .iter()
        .filter_map(|name| state.app_folder(name))
        .filter(|from| !files::same_drive(from, to))
        .map(|from| files::disk_usage(&from))
        .sum();
    if let Some(free) = files::free_space(to)
        && needed > free
    {
        let what = if names.len() == 1 { names[0].clone() } else { format!("The {} apps", names.len()) };
        let why = format!("{what} needs {}, and there's only {} free there.", glib::format_size(needed), glib::format_size(free));
        return Err(CantMove { heading: "Not Enough Room", why });
    }
    Ok(warning)
}

/// What stops the apps named moving to `to`, if anything (besides room,
/// and whether programs can run there: see `check_move`).
fn move_problem(store: &Store, names: &[String], to: &Path) -> Result<(), String> {
    if !to.is_dir() {
        return Err(state::unavailable(to));
    }
    if store.installing.get() > 0 {
        return Err("Something is being added, updated or moved. Try again once it's finished.".into());
    }
    let state = store.state.borrow();
    for name in names {
        if store.running.borrow().contains(name) {
            return Err(format!("{name} is running. Quit it first, so nothing changes while it's moved."));
        }
        if let Some(problem) = state.location_problem(name) {
            return Err(format!("{name} isn't available: {problem}"));
        }
        let from = state.app_folder(name).ok_or_else(|| format!("{name}'s folder name isn't safe to move"))?;
        if to.starts_with(&from) {
            return Err(format!("{name} can't be moved into its own folder"));
        }
        if to.join(name).symlink_metadata().is_ok() {
            return Err(format!("There's already a folder named “{name}” in {}", home_relative(to)));
        }
    }
    Ok(())
}

/// How a move is going.
pub enum MoveStatus {
    /// Copying to another drive (a move on the same drive is instant, so
    /// says nothing): `fraction` of the whole move, and of the app being
    /// copied now (`step` says which), `done` of `total` bytes.
    Copying { fraction: f64, step: String, done: u64, total: u64 },
    /// Copied, and now deleting the original: too late to cancel.
    Deleting,
}

/// Why a move didn't happen.
pub enum MoveFailed {
    Cancelled,
    Error(String),
}

impl MoveFailed {
    pub fn message(&self, name: &str) -> String {
        match self {
            MoveFailed::Cancelled => format!("Moving {name} was cancelled; it's where it was"),
            MoveFailed::Error(e) => format!("Couldn't move {name}: {e}"),
        }
    }
}

/// Move an app's folder into `to` (another drive, say), or back into the
/// library folder. Check it can go there first (`check_move`).
/// `entwine.json` is only changed once it's there, and the original only
/// deleted after that (see `files::Moved`).
pub async fn move_app(store: &Store, name: &str, to: &Path, status: impl Fn(MoveStatus), cancel: &gio::Cancellable) -> Result<Done, MoveFailed> {
    if store.state.borrow().location_of(name) == to {
        return Ok(Done::new(format!("{name} is already in {}", home_relative(to))));
    }
    let _installing = Installing::start(&store.installing);
    let mut done = Done::new(format!("Moved {name} to {}", home_relative(to)));
    move_one(store, name, to, &status, &|_| String::new(), 0.0, 1.0, cancel, &mut done).await?;
    Ok(done)
}

/// Make `to` the library folder, moving every app in the old one there
/// (not those kept elsewhere). Check they can go there first
/// (`check_move`). Each app is recorded as moved as soon as it's there,
/// so the library is right even if the rest can't follow.
pub async fn move_library(store: &Store, to: &Path, status: impl Fn(MoveStatus), cancel: &gio::Cancellable) -> Result<Done, String> {
    let (old, names) = {
        let state = store.state.borrow();
        let names: Vec<String> =
            state.apps.iter().filter(|app| app.overrides.library_location.is_none()).map(|app| app.name.clone()).collect();
        (state.defaults.library_location.clone(), names)
    };
    if old == to {
        return Ok(Done::new(format!("The library folder is already {}", home_relative(to))));
    }
    let _installing = Installing::start(&store.installing);
    let mut done = Done::new(match names.len() {
        0 => format!("The library folder is now {}", home_relative(to)),
        _ => format!("Moved the library to {}", home_relative(to)),
    });
    // Each app's share of the progress: how much it has to copy.
    let sizes: Vec<f64> = {
        let state = store.state.borrow();
        let size = |name: &String| match state.app_folder(name) {
            Some(from) if !files::same_drive(&from, to) => files::tree_size(&from) as f64,
            _ => 0.0,
        };
        names.iter().map(size).collect()
    };
    let total = sizes.iter().sum::<f64>().max(1.0);
    let mut start = 0.0;
    for (i, name) in names.iter().enumerate() {
        let share = sizes[i] / total;
        let step = |_: f64| format!("{name} ({} of {})", i + 1, names.len());
        if let Err(failed) = move_one(store, name, to, &status, &step, start, share, cancel, &mut done).await {
            let moved = if i == 0 { "No apps were moved".to_string() } else { format!("{i} of {} apps were moved", names.len()) };
            return Err(format!("{}. {moved}; the library folder is still {}", failed.message(name), home_relative(&old)));
        }
        start += share;
    }
    // All there: it's the library folder now, so they're simply in it.
    {
        let mut state = store.state.borrow_mut();
        state.defaults.library_location = to.to_path_buf();
        for app in &mut state.apps {
            if app.overrides.library_location.as_deref() == Some(to) {
                app.overrides.library_location = None;
            }
        }
    }
    // (Only if nothing else is in it.)
    let _ = std::fs::remove_dir(&old);
    Ok(done.saved(&store.state.borrow()))
}

/// Move one app's folder into `to`, and record (and save) that it's there.
/// Its progress goes from `start` to `start + share` of the whole move;
/// `step` says what's being moved.
#[allow(clippy::too_many_arguments)]
async fn move_one(
    store: &Store,
    name: &str,
    to: &Path,
    status: &impl Fn(MoveStatus),
    step: &dyn Fn(f64) -> String,
    start: f64,
    share: f64,
    cancel: &gio::Cancellable,
    done: &mut Done,
) -> Result<(), MoveFailed> {
    let (from, library) = {
        let state = store.state.borrow();
        let from = state.app_folder(name).ok_or_else(|| MoveFailed::Error("Its folder name isn't safe to move".into()))?;
        (from, state.defaults.library_location.clone())
    };
    let record = |done: &mut Done| {
        let mut state = store.state.borrow_mut();
        if let Some(app) = state.app_mut(name) {
            app.overrides.library_location = (to != library).then(|| to.to_path_buf());
        }
        if let Err(e) = state.save() {
            done.problems.push(format!("Couldn't save changes to {}: {e}", state::file_path().display()));
        }
    };
    // Nothing on disk (its files were deleted by hand, say): just where to look.
    if !from.exists() {
        record(done);
        return Ok(());
    }
    let total = files::tree_size(&from);
    let copying = !files::same_drive(&from, to);
    let report = |fraction: f64| {
        if copying {
            let done = (fraction * total as f64) as u64;
            status(MoveStatus::Copying { fraction: start + share * fraction, step: step(fraction), done, total });
        }
    };
    report(0.0);
    match files::move_folder(&from, &to.join(name), report, cancel).await {
        Ok(files::Moved::Renamed) => record(done),
        Ok(files::Moved::Copied) => {
            record(done);
            status(MoveStatus::Deleting);
            if let Err(e) = files::remove_folder(&from).await {
                done.problems.push(format!("Moved {name}, but couldn't delete it from {}: {e}", home_relative(&from)));
            }
        }
        Err(_) if cancel.is_cancelled() => return Err(MoveFailed::Cancelled),
        Err(e) => return Err(MoveFailed::Error(e.to_string())),
    }
    Ok(())
}

/// A setting: one of the library's (Preferences), or one of an app's
/// options (its page). An app can override the library's version limit
/// and Auto update; `None` there means it uses the library's again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setting {
    VersionLimit(Option<VersionLimit>),
    AutoUpdate(Option<AutoUpdate>),
    // The library's only.
    AddAction(AddAction),
    MakeExecutable(bool),
    LibraryLayout(LibraryLayout),
    AddToPath(bool),
    // An app's only.
    Executable(bool),
    RunIn(RunIn),
    LaunchOptions(String),
    Source(Option<String>),
    Pattern(Option<String>),
    Homepage(Option<String>),
}

impl Setting {
    /// What it's called, for the middle of a sentence.
    fn name(&self) -> &'static str {
        match self {
            Setting::VersionLimit(_) => "version limit",
            Setting::AutoUpdate(_) => "Auto update",
            Setting::AddAction(_) => "what's done with a file when it's added",
            Setting::MakeExecutable(_) => "whether new apps are made executable",
            Setting::LibraryLayout(_) => "how the Library shows apps",
            Setting::AddToPath(_) => "Add to PATH",
            Setting::Executable(_) => "whether its files may run as programs",
            Setting::RunIn(_) => "folder it runs in",
            Setting::LaunchOptions(_) => "launch options",
            Setting::Source(_) => "source",
            Setting::Pattern(_) => "release file pattern",
            Setting::Homepage(_) => "homepage",
        }
    }

    fn for_app(&self) -> bool {
        !matches!(self, Setting::AddAction(_) | Setting::MakeExecutable(_) | Setting::LibraryLayout(_) | Setting::AddToPath(_))
    }

    fn for_library(&self) -> bool {
        matches!(
            self,
            Setting::VersionLimit(Some(_))
                | Setting::AutoUpdate(Some(_))
                | Setting::AddAction(_)
                | Setting::MakeExecutable(_)
                | Setting::LibraryLayout(_)
                | Setting::AddToPath(_)
        )
    }
}

/// Change a setting: the library's (`app` `None`), or an app's.
pub fn set(state: &mut State, name: Option<&str>, setting: Setting) -> Result<Done, String> {
    let Some(name) = name else { return set_library(state, setting) };
    if !setting.for_app() {
        return Err("That's one of the library's settings, for every app, not one app's".into());
    }
    let what = format!("{name}'s {}", setting.name());
    let setting_kind = SettingKind::of(&setting);
    let app = state.app(name).ok_or_else(|| not_in_library(name))?;
    let mut done = Done::new(match &setting {
        Setting::VersionLimit(None) => format!("{name} now has the library's version limit ({})", state.defaults.version_limit.label().to_lowercase()),
        Setting::AutoUpdate(None) => format!("{name} now has the library's Auto update ({})", state.defaults.auto_update.label().to_lowercase()),
        Setting::VersionLimit(Some(VersionLimit::Unlimited)) => format!("{name} has no version limit now: it keeps every version"),
        Setting::VersionLimit(Some(limit)) => format!("{what} is now {}", limit.label()),
        Setting::AutoUpdate(Some(auto)) => format!("{what} is now {}", auto.label().to_lowercase()),
        Setting::Executable(true) => format!("{name}'s files may run as programs"),
        Setting::Executable(false) => format!("{name}'s files may no longer run as programs"),
        Setting::RunIn(run_in) => format!("{name} now runs in {}", match run_in {
            RunIn::Home => "the home folder",
            RunIn::Data => "its data folder",
            RunIn::Version => "its version's own folder",
        }),
        Setting::LaunchOptions(options) if options.is_empty() => format!("{name} has no launch options now"),
        Setting::LaunchOptions(options) => format!("{what} are now: {options}"),
        Setting::Source(Some(value)) | Setting::Pattern(Some(value)) | Setting::Homepage(Some(value)) => format!("{what} is now {value}"),
        Setting::Source(None) | Setting::Pattern(None) | Setting::Homepage(None) => format!("{name} has no {} now", setting.name()),
        Setting::AddAction(_) | Setting::MakeExecutable(_) | Setting::LibraryLayout(_) | Setting::AddToPath(_) => unreachable!("not an app's"),
    });
    // Checked before anything changes.
    match &setting {
        Setting::VersionLimit(limit) => {
            if let Some(problem) = state.limit_problem(app, limit.unwrap_or(state.defaults.version_limit)) {
                return Err(problem);
            }
        }
        Setting::LaunchOptions(options) => crate::launch::check(options).map_err(|e| format!("Launch options: {e}"))?,
        Setting::Executable(on) => {
            for path in state.version_files(name) {
                if let Err(e) = files::set_executable(&path, *on) {
                    done.problems.push(format!("Couldn't change the permissions of {}: {e}", path.display()));
                }
            }
        }
        _ => {}
    }
    let app = state.app_mut(name).ok_or_else(|| not_in_library(name))?;
    match setting {
        Setting::VersionLimit(limit) => app.overrides.version_limit = limit,
        Setting::AutoUpdate(auto) => app.overrides.auto_update = auto,
        Setting::Executable(on) => app.executable = on,
        Setting::RunIn(run_in) => app.run_in = run_in,
        Setting::LaunchOptions(options) => app.launch_options = options,
        // Any page of a GitHub repository means the repository.
        Setting::Source(url) => app.source_url = url.map(|url| inspect::github_repo(&url).unwrap_or(url)),
        Setting::Pattern(pattern) => app.asset_pattern = pattern,
        Setting::Homepage(url) => app.homepage_url = url,
        Setting::AddAction(_) | Setting::MakeExecutable(_) | Setting::LibraryLayout(_) | Setting::AddToPath(_) => unreachable!("not an app's"),
    }
    let auto_update = matches!(setting_kind, SettingKind::AutoUpdate);
    Ok(scheduled(done.saved(state), state, auto_update))
}

/// Which setting it was, once it's been used up.
enum SettingKind {
    AutoUpdate,
    AddToPath,
    Other,
}

impl SettingKind {
    fn of(setting: &Setting) -> SettingKind {
        match setting {
            Setting::AutoUpdate(_) => SettingKind::AutoUpdate,
            Setting::AddToPath(_) => SettingKind::AddToPath,
            _ => SettingKind::Other,
        }
    }
}

/// After Auto update changes: the timer that updates apps in the
/// background is set up, or taken away, to match (see `schedule`).
fn scheduled(mut done: Done, state: &State, auto_update: bool) -> Done {
    if auto_update {
        match crate::schedule::sync(crate::schedule::wanted(state)) {
            Ok(Some(change)) => done.message += &format!(". {change}"),
            Ok(None) => {}
            Err(why) => done.problems.push(format!("Couldn't change updating in the background: {why}")),
        }
    }
    done
}

fn set_library(state: &mut State, setting: Setting) -> Result<Done, String> {
    if !setting.for_library() {
        return Err(match setting {
            Setting::VersionLimit(None) | Setting::AutoUpdate(None) => {
                format!("The library's {} is the default, so it can't be set to the default", setting.name())
            }
            _ => "That's one of an app's options: say which app".into(),
        });
    }
    let setting_kind = SettingKind::of(&setting);
    let message = match &setting {
        Setting::VersionLimit(Some(limit)) => {
            if let Some(problem) = state.global_limit_problem(*limit) {
                return Err(problem);
            }
            match limit {
                VersionLimit::Unlimited => "There's no version limit now: apps keep every version".into(),
                VersionLimit::Keep(n) => format!("The version limit is now {n}"),
            }
        }
        Setting::AutoUpdate(Some(auto)) => format!("Auto update is now {}", auto.label().to_lowercase()),
        Setting::AddAction(AddAction::Copy) => "Files added are now copied into the library".into(),
        Setting::AddAction(AddAction::Move) => "Files added are now moved into the library".into(),
        Setting::MakeExecutable(true) => "New apps are now made executable".into(),
        Setting::MakeExecutable(false) => "New apps are no longer made executable".into(),
        Setting::LibraryLayout(LibraryLayout::List) => "The Library now shows apps as a list".into(),
        Setting::LibraryLayout(LibraryLayout::Grid) => "The Library now shows apps as a grid".into(),
        Setting::AddToPath(true) => "Add to PATH is on".into(),
        Setting::AddToPath(false) => "Add to PATH is off".into(),
        _ => unreachable!("checked by `for_library`"),
    };
    match setting {
        Setting::VersionLimit(Some(limit)) => state.defaults.version_limit = limit,
        Setting::AutoUpdate(Some(auto)) => state.defaults.auto_update = auto,
        Setting::AddAction(action) => state.add_action = action,
        Setting::MakeExecutable(on) => state.make_executable = on,
        Setting::LibraryLayout(layout) => state.library_layout = layout,
        Setting::AddToPath(on) => state.add_to_path = on,
        _ => unreachable!("checked by `for_library`"),
    }
    let mut done = Done::new(message).saved(state);
    // The link in `~/.local/bin`, made or taken away to match.
    if matches!(setting_kind, SettingKind::AddToPath) {
        match crate::on_path::sync(state.add_to_path) {
            Ok(Some(change)) => done.message = change,
            Ok(None) => {}
            Err(why) => done.problems.push(why),
        }
    }
    let auto_update = matches!(setting_kind, SettingKind::AutoUpdate);
    Ok(scheduled(done, state, auto_update))
}

/// Which preferences the system is out of sync with: Auto update, whose
/// timer updates apps in the background (see `schedule`), and Add to
/// PATH, whose link lets `entwine` be typed in a terminal (see
/// `on_path`). Opening the window only looks (`out_of_sync`); they're put
/// in sync only when the user asks (`sync_preferences`), or changes the
/// setting.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct OutOfSync {
    pub auto_update: Option<AutoUpdateSync>,
    /// The link isn't as Add to PATH says (and syncing can help).
    pub command_line: bool,
}

/// What syncing would do for Auto update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoUpdateSync {
    /// Set the timer up: it never has been (as for a new library).
    Enable,
    /// Mend it, or take it away (Auto update was turned off for every app).
    Sync,
}

/// What `sync_preferences` would change, found without changing anything.
/// (Not what it can't: systemd that can't be asked, or a PATH without
/// `~/.local/bin`.)
pub fn out_of_sync(state: &State) -> OutOfSync {
    let wanted = crate::schedule::wanted(state);
    let timer = crate::schedule::status();
    let auto_update = timer.fixable(wanted).then_some(match wanted && !timer.set_up {
        true => AutoUpdateSync::Enable,
        false => AutoUpdateSync::Sync,
    });
    OutOfSync { auto_update, command_line: crate::on_path::status().fixable(state.add_to_path) }
}

/// Bring the system in sync with the preferences, as `out_of_sync` finds
/// it: set the timer up or take it away, and make or remove the link.
pub fn sync_preferences(state: &State) -> Done {
    let mut changes = Vec::new();
    let mut problems = Vec::new();
    for result in [crate::schedule::sync(crate::schedule::wanted(state)), crate::on_path::sync(state.add_to_path)] {
        match result {
            Ok(Some(change)) => changes.push(change),
            Ok(None) => {}
            Err(why) => problems.push(why),
        }
    }
    let message = match changes.is_empty() {
        true if problems.is_empty() => "Already in sync".into(),
        true => String::new(),
        false => changes.join(". "),
    };
    Done { message, problems }
}

/// What launching an app runs (see `launch::command`), and the folder
/// it's run in (see `RunIn`). `Err`: why it can't be launched.
pub fn launch_command(state: &State, app: &crate::state::App, args: &[String]) -> Result<(Vec<std::ffi::OsString>, PathBuf), String> {
    let name = &app.name;
    let version = app.active().ok_or("It has no versions")?;
    if version.missing {
        return Err("The active version's file isn't in its folder".into());
    }
    let unsafe_name = || "Its folder name isn't safe to use".to_string();
    let path = state.version_file(name, version).ok_or_else(unsafe_name)?;
    let folder = match app.run_in {
        RunIn::Home => Some(glib::home_dir()),
        RunIn::Data => state.data_folder(name),
        RunIn::Version => state.core_folder(name, &version.version_name),
    };
    let command = crate::launch::command(&app.launch_options, &path, args).map_err(|e| format!("Launch options: {e}"))?;
    Ok((command, folder.ok_or_else(unsafe_name)?))
}

/// Start an app on its own (see `launch_command`), the way the desktop
/// starts apps, but in its folder, and still running if Entwine quits.
/// `args` go right after its program. `quit_early` hears if it quits with an
/// error, or crashes, straight away (an AppImage that needs FUSE, or a
/// mistake in its launch options, say): if Entwine is still running then.
pub fn launch(store: &Store, name: &str, args: &[String], quit_early: impl Fn(String) + 'static) -> Result<Done, String> {
    let (command, folder) = {
        let state = store.state.borrow();
        launch_command(&state, state.app(name).ok_or_else(|| not_in_library(name))?, args)?
    };
    // The data folder is only made when it's first needed.
    std::fs::create_dir_all(&folder).map_err(|e| format!("Couldn't make {}: {e}", folder.display()))?;
    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
    launcher.set_cwd(&folder);
    let command: Vec<&std::ffi::OsStr> = command.iter().map(|arg| arg.as_os_str()).collect();
    let process = launcher.spawn(&command).map_err(|e| format!("Couldn't launch {name}: {}", e.message()))?;
    store.running.borrow_mut().push(name.to_string());
    let started = std::time::Instant::now();
    let running = store.running.clone();
    let name = name.to_string();
    // Waiting also collects the process when it ends, so it doesn't linger
    // as a zombie while Entwine is running.
    glib::spawn_future_local(glib::clone!(
        #[to_owned] name,
        async move {
            let waited = process.wait_future().await;
            let mut running = running.borrow_mut();
            if let Some(i) = running.iter().position(|app| *app == name) {
                running.remove(i);
            }
            drop(running);
            if waited.is_err() {
                return;
            }
            let quick = started.elapsed() < std::time::Duration::from_secs(5);
            if quick && process.has_exited() && process.exit_status() != 0 {
                quit_early(format!("{name} quit straight away with exit code {}", process.exit_status()));
            } else if quick && process.has_signaled() {
                quit_early(format!("{name} crashed straight away (signal {})", process.term_sig()));
            }
        }
    ));
    Ok(Done::new(format!("Launching {name}…")))
}

fn not_in_library(name: &str) -> String {
    format!("“{name}” isn't in the library")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{App, Defaults};
    use gtk::glib;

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

    /// A library whose folders aren't on disk, so nothing goes to the
    /// Trash (something already gone counts as moved there).
    fn library(apps: &[(&str, &[&str])]) -> State {
        let library_location = std::env::temp_dir().join(format!("entwine-ops-{}-not-there", std::process::id()));
        State {
            defaults: Defaults { library_location, ..Default::default() },
            apps: apps.iter().map(|(name, versions)| sample(name, versions)).collect(),
            ..Default::default()
        }
    }

    fn names(state: &State) -> Vec<&str> {
        state.apps.iter().map(|app| app.name.as_str()).collect()
    }

    #[test]
    fn removing_an_app() {
        let mut state = library(&[("Foo", &["1.0"]), ("Bar", &["2.0"])]);
        let done = remove_app(&mut state, "Foo").unwrap();
        assert!(done.problems.is_empty(), "{:?}", done.problems);
        assert_eq!(names(&state), ["Bar"]);
        assert_eq!(remove_app(&mut state, "Foo"), Err("“Foo” isn't in the library".into()));
    }

    #[test]
    fn removing_versions() {
        let mut state = library(&[("Foo", &["1.0", "2.0"])]);
        state.pin_version("Foo", Some("2.0"));
        remove_version(&mut state, "Foo", "2.0").unwrap();
        let foo = state.app("Foo").unwrap();
        assert_eq!(foo.versions.len(), 1);
        assert_eq!(foo.pinned_version, None, "removing the pinned version unpins");
        assert!(remove_version(&mut state, "Foo", "1.0").is_err(), "the only version stays");
        assert!(remove_version(&mut state, "Foo", "3.0").is_err());

        // ...unless its file is missing: then the app goes with it.
        state.app_mut("Foo").unwrap().versions[0].missing = true;
        let done = remove_version(&mut state, "Foo", "1.0").unwrap();
        assert!(done.message.contains("no longer in the library"), "{}", done.message);
        assert!(state.apps.is_empty());
    }

    #[test]
    fn renaming() {
        let mut state = library(&[("Foo", &["1.0"]), ("Bar", &["1.0"])]);
        let (new, _) = rename_app(&mut state, "Foo", "  Baz ").unwrap();
        assert_eq!(new, "Baz");
        assert_eq!(names(&state), ["Baz", "Bar"]);
        assert!(rename_app(&mut state, "Baz", "Bar").is_err(), "names are unique");
        assert!(rename_app(&mut state, "Foo", "Qux").is_err(), "Foo is gone");
    }

    #[test]
    fn pinning() {
        let mut state = library(&[("Foo", &["1.0", "2.0"])]);
        pin(&mut state, "Foo", Some("1.0")).unwrap();
        assert_eq!(state.app("Foo").unwrap().active().unwrap().version_name, "1.0");
        assert!(pin(&mut state, "Foo", Some("3.0")).is_err());
        pin(&mut state, "Foo", None).unwrap();
        assert_eq!(state.app("Foo").unwrap().active().unwrap().version_name, "2.0");
        assert!(pin(&mut state, "Foo", None).unwrap().message.contains("isn't pinned"));
    }

    #[test]
    fn rescanning_finds_missing_and_unknown_files() {
        let mut state = library(&[("Foo", &["1.0", "2.0"])]);
        let root = std::env::temp_dir().join(format!("entwine-ops-rescan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        state.defaults.library_location = root.clone();
        let core = |app: &str, version: &str| root.join(app).join(VERSIONS).join(version).join(CORE);
        for (app, version, file) in [("Foo", "1.0", "Foo-1.0.AppImage"), ("Bar", "1.0", "bar.AppImage")] {
            std::fs::create_dir_all(core(app, version)).unwrap();
            std::fs::write(core(app, version).join(file), "").unwrap();
        }

        let scanned = rescan(&mut state, false);
        assert!(scanned.notes.is_empty(), "{:?}", scanned.notes);
        assert_eq!(scanned.missing, [("Foo".to_string(), "2.0".to_string())]);
        assert_eq!(state.app("Foo").unwrap().versions.iter().map(|v| v.missing).collect::<Vec<_>>(), [false, true]);
        assert_eq!(scanned.unknown, [Unknown { app: "Bar".into(), version: "1.0".into(), file: "bar.AppImage".into() }]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A script with a `storage` folder beside it, and a library to add it
    /// to, in a temporary folder of their own (`name`).
    fn script_and_library(name: &str) -> (PathBuf, PathBuf, State) {
        let root = std::env::temp_dir().join(format!("entwine-ops-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let script = root.join("download/tool.sh");
        std::fs::create_dir_all(root.join("download/storage")).unwrap();
        std::fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut state = library(&[]);
        state.defaults.library_location = root.join("library");
        (root, script, state)
    }

    #[test]
    fn planning_an_addition() {
        let (root, script, mut state) = script_and_library("plan");
        let plan = plan_add(&state, &script, AddChoices::default()).unwrap();
        assert_eq!(plan.plan.outcome, Outcome::NewApp);
        assert_eq!(plan.items.len(), 1, "what's beside a file stays there unless asked");

        let choices = || AddChoices { name: Some("Tool".into()), places: vec![("storage".into(), Place::Data)], ..Default::default() };
        let plan = plan_add(&state, &script, choices()).unwrap();
        assert_eq!(plan.plan.entry.name, "Tool");
        assert_eq!(plan.items.len(), 2);
        assert_eq!(plan.plan.entry.run_in, RunIn::Data, "runs where its data is");

        let wrong = AddChoices { places: vec![("nope".into(), Place::Data)], ..Default::default() };
        assert!(plan_add(&state, &script, wrong).err().unwrap().contains("there's: storage"));
        assert!(plan_add(&state, &root.join("download/storage"), AddChoices::default()).err().unwrap().contains("no program"));

        state.apps.push(sample("Tool", &["1.0"]));
        assert!(plan_add(&state, &script, choices()).err().unwrap().contains("already in the library"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn installing_an_addition() {
        let (root, script, state) = script_and_library("install");
        let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
        let choices = AddChoices {
            version: Some("1.0".into()),
            places: vec![("storage".into(), Place::Data)],
            action: Some(AddAction::Move),
            ..Default::default()
        };
        let AddPlan { addition, info, plan, items, action } = plan_add(&store.state.borrow(), &script, choices).unwrap();
        let installing = install(&store, &info, plan, &items, action, |_| {});
        let (outcome, done) = glib::MainContext::new().block_on(installing).unwrap();
        addition.tidy_up();
        assert_eq!(outcome, Outcome::NewApp, "{}", done.message);
        assert!(done.problems.is_empty(), "{:?}", done.problems);
        assert_eq!(store.installing.get(), 0);

        let app = root.join("library/tool");
        assert!(app.join("versions/1.0/core/tool.sh").is_file());
        assert!(app.join("data/storage").is_dir());
        assert!(!script.exists(), "moved");
        let state = store.state.borrow();
        assert_eq!(state.app("tool").unwrap().active().unwrap().version_name, "1.0");
        drop(state);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn settings() {
        let mut state = library(&[("Foo", &["1.0", "2.0", "3.0"])]);
        state.defaults.version_limit = VersionLimit::Keep(5);
        assert!(set(&mut state, None, Setting::VersionLimit(Some(VersionLimit::Keep(2)))).is_err(), "Foo has 3");
        set(&mut state, None, Setting::VersionLimit(Some(VersionLimit::Keep(4)))).unwrap();
        assert!(set(&mut state, Some("Foo"), Setting::VersionLimit(Some(VersionLimit::Keep(2)))).is_err());
        set(&mut state, Some("Foo"), Setting::VersionLimit(Some(VersionLimit::Unlimited))).unwrap();
        assert_eq!(state.app("Foo").unwrap().overrides.version_limit, Some(VersionLimit::Unlimited));
        set(&mut state, Some("Foo"), Setting::VersionLimit(None)).unwrap();
        assert_eq!(state.app("Foo").unwrap().overrides.version_limit, None);

        assert!(set(&mut state, None, Setting::AutoUpdate(None)).is_err(), "the library's is the default");
        assert!(set(&mut state, None, Setting::RunIn(RunIn::Data)).is_err(), "an app's");
        assert!(set(&mut state, Some("Foo"), Setting::LibraryLayout(LibraryLayout::Grid)).is_err(), "the library's");
        assert!(set(&mut state, Some("Foo"), Setting::LaunchOptions("\"unclosed".into())).is_err());
        set(&mut state, Some("Foo"), Setting::Source(Some("https://github.com/owner/repo/releases".into()))).unwrap();
        assert_eq!(state.app("Foo").unwrap().source_url.as_deref(), Some("https://github.com/owner/repo"));
        set(&mut state, None, Setting::AddAction(AddAction::Move)).unwrap();
        assert_eq!(state.add_action, AddAction::Move);
    }

    #[test]
    fn launching_needs_a_version_that_is_there() {
        let mut state = library(&[("Foo", &["1.0"])]);
        let (command, folder) = launch_command(&state, state.app("Foo").unwrap(), &[]).unwrap();
        assert!(command[0].to_string_lossy().ends_with("Foo/versions/1.0/core/Foo-1.0.AppImage"), "{command:?}");
        assert_eq!(folder, glib::home_dir());
        state.app_mut("Foo").unwrap().versions[0].missing = true;
        assert!(launch_command(&state, state.app("Foo").unwrap(), &[]).is_err());
    }

    #[test]
    fn moving_an_app_and_the_library() {
        let (root, script, state) = script_and_library("move");
        let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
        let plan = plan_add(&store.state.borrow(), &script, AddChoices { version: Some("1.0".into()), ..Default::default() }).unwrap();
        let context = glib::MainContext::new();
        context.block_on(install(&store, &plan.info, plan.plan, &plan.items, plan.action, |_| {})).unwrap();

        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let names = ["tool".to_string()];
        assert!(check_move(&store, &names, &root.join("not-there")).is_err());
        assert!(check_move(&store, &names, &root.join("library/tool/data")).is_err(), "not into itself");
        check_move(&store, &names, &elsewhere).unwrap();
        store.running.borrow_mut().push("tool".into());
        assert!(check_move(&store, &names, &elsewhere).err().unwrap().why.contains("running"));
        store.running.borrow_mut().clear();

        let cancel = gio::Cancellable::new();
        context.block_on(move_app(&store, "tool", &elsewhere, |_| {}, &cancel)).ok().unwrap();
        assert!(elsewhere.join("tool/versions/1.0/core/tool.sh").is_file());
        assert_eq!(store.state.borrow().location_of("tool"), elsewhere);

        // Moving the library leaves apps kept elsewhere where they are.
        let library = root.join("library2");
        std::fs::create_dir_all(&library).unwrap();
        context.block_on(move_library(&store, &library, |_| {}, &cancel)).unwrap();
        assert_eq!(store.state.borrow().defaults.library_location, library);
        assert_eq!(store.state.borrow().location_of("tool"), elsewhere);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn due_by_auto_update() {
        let mut state = library(&[("Foo", &["1.0"]), ("Bar", &["1.0"])]);
        state.app_mut("Foo").unwrap().source_url = Some("https://github.com/owner/foo".into());
        let due = |state: &State, name: &str| due(state, state.app(name).unwrap());
        assert!(due(&state, "Foo"), "never checked");
        assert!(!due(&state, "Bar"), "can't be checked: no source");

        let ago = |hours: i64| glib::DateTime::now_local().unwrap().add_hours(-hours as i32).unwrap().format_iso8601().unwrap().to_string();
        state.app_mut("Foo").unwrap().last_checked = Some(ago(2));
        assert!(!due(&state, "Foo"), "daily, by default");
        state.app_mut("Foo").unwrap().overrides.auto_update = Some(AutoUpdate::Hourly);
        assert!(due(&state, "Foo"));
        state.app_mut("Foo").unwrap().last_checked = Some(state::timestamp_now());
        assert!(!due(&state, "Foo"), "just checked");
        state.app_mut("Foo").unwrap().overrides.auto_update = None;
        state.app_mut("Foo").unwrap().last_checked = Some(ago(24));
        assert!(due(&state, "Foo"), "a day ago");
        state.defaults.auto_update = AutoUpdate::Off;
        assert!(!due(&state, "Foo"), "Auto update off");
    }
}
