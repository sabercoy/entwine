//! The rules for changing the library: adding a version (where it goes,
//! what the version limit removes, what's active), pinning, removing and renaming,
//! and the checks behind them.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

use gtk::glib;

use super::{App, AppType, Overrides, RunIn, VersionLimit, State, AutoUpdate, Version};
use crate::inspect::{Inspection, Kind};
use crate::version;

/// In an app's folder: the folder holding a folder for each version...
pub const VERSIONS: &str = "versions";
/// ...and the folder for files the app makes or keeps, shared by all its
/// versions (and kept through updates).
pub const DATA: &str = "data";
/// ...and the folder for what Entwine keeps for the app. In the app's
/// folder, for every version: the icon the user chose, which overrides
/// the versions' own. In a version's folder, for that version: the icon it
/// came with.
pub const ASSETS: &str = "assets";
/// In a version's folder: the folder holding exactly what was added (an
/// AppImage, say, or everything from a folder), kept apart from Entwine's
/// `assets` so neither can clash with or be mistaken for the other.
pub const CORE: &str = "core";

/// What adding a dropped file to the library will do (or did).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    NewApp,
    /// Added as a new version, and it's the active one now (it's the
    /// newest, and no version is pinned).
    Active,
    /// Added as a new version, but `active` is still the active one: it's
    /// pinned, or newer than the one added.
    NotActive { active: String },
    AlreadyKnown,
    /// Not added: the app already has `limit` versions, and making
    /// room would mean removing this one, or (`pinned`) the pinned version.
    AtLimit { limit: usize, pinned: Option<String> },
    /// Not added: a different app with the same name is already in the library.
    NameTaken,
    /// Not added as a new app: it's `app`, which is already in the library
    /// (the same app ID or source). New versions go on the app's page.
    BelongsTo { app: String },
    /// Not added as a new version: it's a different app from the one it was
    /// meant for. `other`: the app in the library it is, if it's one.
    DifferentApp { other: Option<String> },
    /// Not added as a new version: it's a different type of file from the
    /// app it was meant for (a script, say, for an AppImage), so it's a
    /// different app.
    DifferentType { file: AppType, app: AppType },
    /// Not added as a new version: the app it was meant for is no longer
    /// in the library.
    AppGone,
}

/// What a dropped file is meant to be, which is where it was dropped:
/// onto the Library, a new app; onto an app's page, a new version of it.
/// Nothing is ever guessed from a name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Target {
    #[default]
    NewApp,
    /// A new version of the app with this name.
    VersionOf(String),
}

/// A dropped file, ready to be installed and then committed to the library.
/// Planning first means nothing is recorded unless the copy/move succeeds.
pub struct Plan {
    /// The library entry for this file, holding just this one version.
    pub entry: App,
    pub outcome: Outcome,
    /// Where the file will be copied or moved to.
    pub destination: PathBuf,
    /// The app's own settings to apply when it's committed, also to an app
    /// already in the library (see [`Details::overrides`]).
    pub overrides: Option<Overrides>,
    /// Likewise, the folder to run the app in...
    pub run_in: Option<RunIn>,
    /// ...and its launch options.
    pub launch_options: Option<String>,
    pub target: Target,
    /// The app's ID becomes the file's (see `plan_update`), not just filled
    /// in if it had none.
    pub new_app_id: bool,
}

impl Plan {
    pub fn version(&self) -> &Version {
        &self.entry.versions[0]
    }

    /// The folder the version's files will be in (its `core` folder):
    /// `destination`, without the program's path within it.
    pub fn core_folder(&self) -> PathBuf {
        let mut folder = self.destination.clone();
        for _ in Path::new(&self.version().file_name).components() {
            folder.pop();
        }
        folder
    }

    /// The version's folder: its `core` folder's, and its `assets`.
    pub fn version_folder(&self) -> PathBuf {
        let mut folder = self.core_folder();
        folder.pop();
        folder
    }

    /// The app's data folder (see `DATA`), next to its `versions` folder.
    pub fn data_folder(&self) -> PathBuf {
        let mut folder = self.version_folder();
        // `<app>/versions/<version>`
        folder.pop();
        folder.pop();
        folder.join(DATA)
    }

    /// The folder the app's folder is in: the library folder, or the app's
    /// own location (see `Overrides::library_location`).
    pub fn location(&self) -> PathBuf {
        let mut folder = self.version_folder();
        // `<location>/<app>/versions/<version>`
        for _ in 0..3 {
            folder.pop();
        }
        folder
    }
}

/// What the Add to Library form shows for a dropped file, and lets the user
/// change before it's added: everything about the new library entry that
/// isn't simply a fact about the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Details {
    /// Also the app's folder name.
    pub name: String,
    /// Also the version's folder name.
    pub version: String,
    pub app_id: Option<String>,
    pub source_url: Option<String>,
    pub asset_pattern: Option<String>,
    pub homepage_url: Option<String>,
    /// Whether its file may run as a program. (A new version of an app
    /// already in the library follows that app's setting instead.)
    pub executable: bool,
    /// The app's own Version limit and Auto update. `Some`: set them, also
    /// for an app already in the library (where a higher version limit can
    /// make room for this version). `None`: leave an existing app's as they
    /// are, and give a new one none (so it uses the global settings).
    pub overrides: Option<Overrides>,
    /// The folder to run the app in; `None` like `overrides`.
    pub run_in: Option<RunIn>,
    /// Its launch options (see `launch`); `None` like `overrides`.
    pub launch_options: Option<String>,
    /// Search keywords, for a new app (see `App::keywords`).
    pub keywords: Vec<String>,
    /// The SHA-256 of what it came as, if it's known: then a version with
    /// a different one is never taken for it (see `has_version`).
    pub sha256: Option<String>,
    /// Whether a new app is in the app launcher (see `App::desktop_entry`);
    /// `None`: as suits what it is.
    pub desktop_entry: Option<bool>,
    /// Unpack it, if it's an AppImage (see `App::unpack`). Only for an
    /// AppImage added on its own: one that comes with other files, or in a
    /// folder, is added as it is.
    pub unpack: bool,
    /// Its updates include pre-releases, for a new app (see
    /// `App::pre_releases`).
    pub pre_releases: bool,
}

impl Details {
    /// What the file says about itself (or its name suggests), as a
    /// starting point. Versionless files get an `unversioned-<time>` version.
    pub fn detected(info: &Inspection, executable: bool) -> Details {
        let meta = &info.meta;
        let version = match &meta.version {
            Some(v) => folder_name(v),
            None => format!("unversioned-{}", now("%Y-%m-%d-%H%M%S")),
        };
        Details {
            name: folder_name(meta.name.as_deref().unwrap_or(&info.file_name)),
            version,
            app_id: meta.app_id.clone(),
            source_url: meta.source_url.clone(),
            asset_pattern: meta.asset_pattern.clone(),
            homepage_url: meta.homepage_url.clone(),
            executable,
            overrides: None,
            run_in: None,
            launch_options: None,
            keywords: Vec::new(),
            sha256: None,
            desktop_entry: None,
            unpack: info.needs_missing_fuse,
            pre_releases: info.meta.pre_releases,
        }
    }
}

/// Search keywords as typed: words separated by commas, semicolons or
/// spaces, without repeats.
pub fn parse_keywords(text: &str) -> Vec<String> {
    merge_keywords([text.split([',', ';']).flat_map(str::split_whitespace).map(String::from).collect()])
}

/// Lists of search keywords as one, in order, without repeats (whatever
/// their case) or empty ones.
pub fn merge_keywords(lists: impl IntoIterator<Item = Vec<String>>) -> Vec<String> {
    let mut merged: Vec<String> = Vec::new();
    for word in lists.into_iter().flatten() {
        let word = word.trim().to_string();
        if !word.is_empty() && !merged.iter().any(|seen| seen.to_lowercase() == word.to_lowercase()) {
            merged.push(word);
        }
    }
    merged
}

/// What a name for an app's or a version's folder can't be.
const FOLDER_NAME_RULE: &str = "Can't contain “/”, start with “.”, or be over 100 characters";

/// Check a name typed for an app's or a version's folder. Returns it
/// trimmed, or why it can't be used.
pub fn check_folder_name(input: &str) -> Result<String, String> {
    let name = input.trim();
    if name.is_empty() {
        return Err("Can't be empty".into());
    }
    if folder_name(name) != name {
        return Err(FOLDER_NAME_RULE.into());
    }
    Ok(name.to_string())
}

/// The result of adding a file to the library.
pub struct Committed {
    pub outcome: Outcome,
    /// Version folders (or a file) that left the library. The caller moves
    /// them to the Trash.
    pub retired: Vec<PathBuf>,
}

impl State {
    /// The plan for a downloaded update of the app named `name`.
    /// `unpackable`: it's an AppImage on its own (not from an archive), so
    /// it's unpacked if the app's AppImages are (see `App::unpack`).
    /// Returns `None` for files that aren't apps (folders, archives, ...).
    pub fn plan_update(&self, info: &Inspection, name: &str, sha256: Option<String>, unpackable: bool) -> Option<Plan> {
        let target = Target::VersionOf(name.to_string());
        let mut details = self.details(info, &target);
        details.sha256 = sha256;
        details.unpack &= unpackable;
        // An update leaves the app's settings as they are.
        details.overrides = None;
        details.run_in = None;
        details.launch_options = None;
        // From a source that names its one file (a feed, or a zsync file),
        // checked against the checksum it gives: the publisher's own app,
        // even under an app ID it's changed (LibreWolf's went from
        // `io.gitlab.librewolf-community` to `net.librewolf.LibreWolf`). It
        // takes the new one. (A GitHub release's file is picked by a
        // pattern, which could pick another app's: there it's refused.)
        let renamed = self.app(name).filter(|app| {
            app.source_url.as_deref().is_some_and(crate::releases::names_its_file)
                && app.app_id.is_some()
                && details.app_id.is_some()
                && details.app_id != app.app_id
                // (Not to another app's in the library.)
                && !self.apps.iter().any(|other| other.app_id == details.app_id)
        });
        let Some(app) = renamed else { return self.plan_with(info, &details, &target) };
        let new_id = std::mem::replace(&mut details.app_id, app.app_id.clone());
        let mut plan = self.plan_with(info, &details, &target)?;
        plan.entry.app_id = new_id;
        plan.new_app_id = true;
        Some(plan)
    }

    /// The details to start the Add to Library form with: what the file
    /// says, and for a new version, the name and settings the library
    /// already has for its app. (They start with no settings of their own,
    /// for a new app.)
    pub fn details(&self, info: &Inspection, target: &Target) -> Details {
        let mut details = Details::detected(info, self.make_executable);
        let app = match target {
            Target::NewApp => None,
            Target::VersionOf(name) => self.app(name),
        };
        if let Some(app) = app {
            details.name = app.name.clone();
            details.unpack |= app.unpack;
        }
        details.overrides = Some(app.map(|app| app.overrides.clone()).unwrap_or_default());
        details.run_in = Some(app.map(|app| app.run_in).unwrap_or_default());
        details.launch_options = Some(app.map(|app| app.launch_options.clone()).unwrap_or_default());
        details
    }

    /// Work out what adding this file would do, with the details chosen
    /// for it, without changing anything. Returns `None` for files that
    /// aren't apps (folders, archives, ...).
    pub fn plan_with(&self, info: &Inspection, details: &Details, target: &Target) -> Option<Plan> {
        let mut entry = new_entry(info, details)?;
        let outcome = match target {
            Target::NewApp => match self.find_app(&entry) {
                Some(existing) => Outcome::BelongsTo { app: existing.name.clone() },
                // A different app with the same name would share its folder.
                None if self.app(&entry.name).is_some() => Outcome::NameTaken,
                None => Outcome::NewApp,
            },
            Target::VersionOf(name) => match self.app(name) {
                None => Outcome::AppGone,
                Some(app) => {
                    // Install into the app's folder, with the same
                    // permissions as its other versions.
                    entry.name = app.name.clone();
                    entry.executable = app.executable;
                    let other = self.find_app(&entry).filter(|other| other.name != app.name);
                    let version = entry.versions[0].clone();
                    if let Some(other) = other {
                        Outcome::DifferentApp { other: Some(other.name.clone()) }
                    } else if app.is_same_app(&entry) == Some(false) {
                        Outcome::DifferentApp { other: None }
                    } else if entry.kind != app.kind {
                        Outcome::DifferentType { file: entry.kind, app: app.kind }
                    } else if has_version(app, &version) {
                        Outcome::AlreadyKnown
                    } else {
                        // Try it on a copy of the app to see where it would land.
                        let mut trial = app.clone();
                        let limit = self.limit_with(app, details.overrides.as_ref());
                        trial.add_version(version, limit.limit()).0
                    }
                }
            },
        };
        let version = &entry.versions[0];
        // A new app goes where the form says; a new version, wherever its
        // app is (it's only ever moved as a whole).
        let location = match target {
            Target::NewApp => details.overrides.as_ref().and_then(|o| o.library_location.clone()),
            Target::VersionOf(name) => Some(self.location_of(name).to_path_buf()),
        };
        let location = location.unwrap_or_else(|| self.defaults.library_location.clone());
        let destination = location
            .join(&entry.name)
            .join(VERSIONS)
            .join(&version.version_name)
            .join(CORE)
            .join(&version.file_name);
        Some(Plan {
            entry,
            outcome,
            destination,
            overrides: details.overrides.clone(),
            run_in: details.run_in,
            launch_options: details.launch_options.clone(),
            target: target.clone(),
            new_app_id: false,
        })
    }

    /// Add a planned file to the library once it's installed, applying the
    /// version limit and any settings chosen for the app. Re-checks against
    /// the current library, since other drops may have finished since the
    /// plan was made.
    pub fn commit_plan(&mut self, plan: Plan) -> Committed {
        let Plan { mut entry, overrides, run_in, launch_options, target, destination, new_app_id, .. } = plan;
        let version = entry.versions.remove(0);
        // Not added after all: retire just the installed file, where it was
        // installed. (Its folder may be another app's.)
        let refuse = |outcome| Committed { outcome, retired: vec![destination.clone()] };
        // Find by index rather than holding a reference: Rust won't let us
        // keep a `&mut` into `apps` while also reading `self`.
        let index = match &target {
            Target::NewApp => {
                if let Some(existing) = self.find_app(&entry) {
                    return refuse(Outcome::BelongsTo { app: existing.name.clone() });
                }
                if self.app(&entry.name).is_some() {
                    return refuse(Outcome::NameTaken);
                }
                entry.versions = vec![version];
                if let Some(overrides) = overrides {
                    entry.overrides = overrides;
                }
                if let Some(run_in) = run_in {
                    entry.run_in = run_in;
                }
                if let Some(options) = launch_options {
                    entry.launch_options = options;
                }
                self.apps.push(entry);
                return Committed { outcome: Outcome::NewApp, retired: Vec::new() };
            }
            Target::VersionOf(name) => match self.apps.iter().position(|app| app.name == *name) {
                Some(index) => index,
                None => return refuse(Outcome::AppGone),
            },
        };
        let existing = &self.apps[index];
        if has_version(existing, &version) {
            return Committed { outcome: Outcome::AlreadyKnown, retired: Vec::new() };
        }
        let version_limit = self.limit_with(existing, overrides.as_ref());

        let app = &mut self.apps[index];
        let version_name = version.version_name.clone();
        let (outcome, removed) = app.add_version(version, version_limit.limit());
        let name = app.name.clone();

        if let Outcome::AtLimit { .. } = outcome {
            // Only possible if another drop got in first: the file has
            // already been installed, so retire its folder again.
            let retired = self.version_folder(&name, &version_name).into_iter().collect();
            return Committed { outcome, retired };
        }

        // Keep anything we already knew; only fill in gaps.
        app.app_id = match new_app_id {
            true => entry.app_id.or(app.app_id.take()),
            false => app.app_id.take().or(entry.app_id),
        };
        // (The newest version's: it changes with the Electron it's built on.)
        app.window_class = entry.window_class.or(app.window_class.take());
        app.icon_name = entry.icon_name.or(app.icon_name.take());
        app.source_url = app.source_url.take().or(entry.source_url);
        app.asset_pattern = app.asset_pattern.take().or(entry.asset_pattern);
        app.homepage_url = app.homepage_url.take().or(entry.homepage_url);
        if let Some(overrides) = overrides {
            // Where it is changes only by moving it.
            let library_location = app.overrides.library_location.take();
            app.overrides = Overrides { library_location, ..overrides };
        }
        if let Some(run_in) = run_in {
            app.run_in = run_in;
        }
        if let Some(options) = launch_options {
            app.launch_options = options;
        }

        let retired = removed.iter().filter_map(|v| self.version_folder(&name, &v.version_name)).collect();
        Committed { outcome, retired }
    }

    /// The app in the library this entry reliably is (see
    /// `App::is_same_app`), if any.
    pub fn find_app(&self, entry: &App) -> Option<&App> {
        self.apps.iter().find(|app| app.is_same_app(entry) == Some(true))
    }

    /// Look up an app by its name (which is also its folder name).
    pub fn app(&self, name: &str) -> Option<&App> {
        self.apps.iter().find(|app| app.name == name)
    }

    pub fn app_mut(&mut self, name: &str) -> Option<&mut App> {
        self.apps.iter_mut().find(|app| app.name == name)
    }

    /// How many versions this app keeps, counting its own override.
    pub fn version_limit(&self, app: &App) -> VersionLimit {
        app.overrides.version_limit.unwrap_or(self.defaults.version_limit)
    }

    /// The version limit an app would have with these settings of
    /// its own (`None`: the ones it has).
    fn limit_with(&self, app: &App, overrides: Option<&Overrides>) -> VersionLimit {
        let own = overrides.map_or(app.overrides.version_limit, |o| o.version_limit);
        own.unwrap_or(self.defaults.version_limit)
    }

    /// How often this app updates on its own, counting its own override.
    pub fn auto_update(&self, app: &App) -> AutoUpdate {
        app.overrides.auto_update.unwrap_or(self.defaults.auto_update)
    }

    /// Why a newer version of this app can't be installed, if it
    /// can't: it's at its limit, and the pinned version is its oldest, so
    /// making room would mean removing the pinned version or a newer one.
    /// (Versions older than the pinned one are removed to make room.)
    pub fn update_blocked(&self, app: &App) -> Option<String> {
        if let Some(problem) = self.location_problem(&app.name) {
            return Some(problem);
        }
        let limit = self.version_limit(app).limit()?;
        let pinned = app.pinned_version.as_ref()?;
        let oldest = app.versions.first()?;
        (app.versions.len() >= limit && oldest.version_name == *pinned)
            .then(|| format!("The version limit ({limit}) is reached and {pinned} is pinned"))
    }

    /// Why an app can't keep to `version_limit`, if it can't: it
    /// already has more than that. (Lowering the limit never removes
    /// versions; the user has to choose which to remove.)
    pub fn limit_problem(&self, app: &App, version_limit: VersionLimit) -> Option<String> {
        let limit = version_limit.limit()?;
        let count = app.versions.len();
        (count > limit).then(|| {
            format!("“{}” has {count} versions. Remove some of them first to keep fewer.", app.name)
        })
    }

    /// The same check for the global limit, against every app that
    /// uses it (has no override of its own).
    pub fn global_limit_problem(&self, version_limit: VersionLimit) -> Option<String> {
        self.apps
            .iter()
            .filter(|app| app.overrides.version_limit.is_none())
            .max_by_key(|app| app.versions.len())
            .and_then(|app| self.limit_problem(app, version_limit))
    }

    /// The lowest global limit allowed: the most versions any app
    /// using the global limit has.
    pub fn min_global_limit(&self) -> u32 {
        let most = self.apps.iter().filter(|app| app.overrides.version_limit.is_none()).map(|app| app.versions.len());
        most.max().unwrap_or(1).max(1) as u32
    }

    /// The folder an app's folder is in: its own location, if it has one,
    /// else the library folder. (The library folder, too, for an app that
    /// isn't in the library.)
    pub fn location_of(&self, name: &str) -> &Path {
        let own = self.app(name).and_then(|app| app.overrides.library_location.as_deref());
        own.unwrap_or(&self.defaults.library_location)
    }

    /// Why an app's location can't be used, if it can't: one of its own
    /// that isn't there (on a drive that isn't connected, say). The library
    /// folder is always usable: it's made when it's first needed.
    pub fn location_problem(&self, name: &str) -> Option<String> {
        let location = self.app(name)?.overrides.library_location.as_deref()?;
        (!location.is_dir()).then(|| unavailable(location))
    }

    /// The app's folder, if its name is a plain folder name.
    pub fn app_folder(&self, name: &str) -> Option<PathBuf> {
        is_plain(name).then(|| self.location_of(name).join(name))
    }

    /// The app's data folder (see `DATA`), if its name is a plain folder name.
    pub fn data_folder(&self, name: &str) -> Option<PathBuf> {
        Some(self.app_folder(name)?.join(DATA))
    }

    /// Where a version's folder is, whether or not the names are safe (for
    /// planning; see `version_folder`).
    fn version_folder_unchecked(&self, name: &str, version: &str) -> PathBuf {
        self.location_of(name).join(name).join(VERSIONS).join(version)
    }

    /// The installed program of an app's version, if all the names are safe.
    pub fn version_file(&self, name: &str, version: &Version) -> Option<PathBuf> {
        let folder = self.core_folder(name, &version.version_name)?;
        is_inside(&version.file_name).then(|| folder.join(&version.file_name))
    }

    /// The installed file of every version of an app.
    pub fn version_files(&self, name: &str) -> Vec<PathBuf> {
        let Some(app) = self.app(name) else { return Vec::new() };
        app.versions.iter().filter_map(|v| self.version_file(name, v)).collect()
    }

    /// Pin a version, so it's the one that runs even once newer ones are
    /// installed, or (`None`) unpin, so the newest runs.
    pub fn pin_version(&mut self, name: &str, version: Option<&str>) {
        if let Some(app) = self.app_mut(name)
            && version.is_none_or(|version| app.versions.iter().any(|v| v.version_name == version))
        {
            app.pinned_version = version.map(str::to_string);
        }
    }

    /// Remove one version from the library. Returns its folder, for the
    /// caller to move to the Trash. The last version that isn't missing
    /// can't be removed (that's removing the app); a missing one always
    /// can. Removing the pinned version unpins, so the newest runs. An app
    /// left with no versions is removed from the library.
    pub fn remove_version(&mut self, name: &str, version: &str) -> Result<PathBuf, &'static str> {
        let folder = self.version_folder(name, version).ok_or("That version's folder name isn't safe to remove")?;
        let app = self.app_mut(name).ok_or("That app isn't in the library")?;
        let target = app.versions.iter().find(|v| v.version_name == version).ok_or("That version isn't in the library")?;
        if !target.missing && app.versions.iter().filter(|v| !v.missing).count() == 1 {
            return Err("This is the app's only version; remove the app instead");
        }
        app.versions.retain(|v| v.version_name != version);
        if app.pinned_version.as_deref() == Some(version) {
            app.pinned_version = None;
        }
        if app.versions.is_empty() {
            self.apps.retain(|app| app.name != name);
        }
        Ok(folder)
    }

    /// Add a file that's already in the library folder (found by a rescan)
    /// under the app and version folders it's in. Nothing is moved, and
    /// nothing is removed for the version limit.
    pub fn adopt(&mut self, info: &Inspection, name: &str, version: &str, executable: bool) -> Option<Outcome> {
        let mut details = Details::detected(info, executable);
        details.name = name.to_string();
        details.version = version.to_string();
        let mut entry = new_entry(info, &details)?;
        // `new_entry` cleans names up; these are the folders the file is in.
        entry.name = name.to_string();
        entry.versions[0].version_name = version.to_string();
        let Some(app) = self.app_mut(name) else {
            self.apps.push(entry);
            return Some(Outcome::NewApp);
        };
        let version = entry.versions.remove(0);
        if has_version(app, &version) {
            return Some(Outcome::AlreadyKnown);
        }
        Some(app.add_version(version, None).0)
    }

    /// Remove an app and all its versions from the library. Returns
    /// its folder, for the caller to move to the Trash.
    pub fn remove_app(&mut self, name: &str) -> Option<PathBuf> {
        let folder = self.app_folder(name)?;
        let before = self.apps.len();
        self.apps.retain(|app| app.name != name);
        (self.apps.len() < before).then_some(folder)
    }

    /// Check a name the user typed for an app (`renaming`: the app's current
    /// name, if it's a rename). Returns the name to use, or why it can't be.
    pub fn check_new_name(&self, renaming: Option<&str>, input: &str) -> Result<String, String> {
        let name = input.trim();
        if name.is_empty() {
            return Err("Enter a name".into());
        }
        if folder_name(name) != name {
            return Err(FOLDER_NAME_RULE.into());
        }
        if let Some(other) = self.app(name)
            && Some(other.name.as_str()) != renaming
        {
            return Err(format!("“{name}” is already the name of an app in the library"));
        }
        Ok(name.to_string())
    }

    /// Rename an app, and its folder on disk to match. Returns the new name.
    pub fn rename_app(&mut self, old: &str, input: &str) -> Result<String, String> {
        let new = self.check_new_name(Some(old), input)?;
        if new == old {
            return Ok(new);
        }
        let from = self.app_folder(old).ok_or("The app's current folder name isn't safe to rename")?;
        // Next to where it is now (not wherever an app named `new` would go).
        let to = from.with_file_name(&new);
        if to.exists() {
            return Err(format!("There's already a folder named “{new}” in {}", self.location_of(old).display()));
        }
        // An app whose folder is missing (e.g. deleted by hand) is just renamed.
        if from.exists() {
            fs::rename(&from, &to).map_err(|e| format!("Couldn't rename its folder: {e}"))?;
        }
        if let Some(app) = self.app_mut(old) {
            app.name = new.clone();
            // Still found in the app launcher by the name it had.
            app.keywords = merge_keywords([app.keywords.clone(), vec![old.to_string()]]);
        }
        Ok(new)
    }

    /// The folder holding one version. `None` if either name isn't a plain
    /// folder name, so a hand-edited `..` in `entwine.json` can never
    /// point a deletion outside the library.
    pub fn version_folder(&self, name: &str, version_name: &str) -> Option<PathBuf> {
        (is_plain(name) && is_plain(version_name)).then(|| self.version_folder_unchecked(name, version_name))
    }

    /// The folder holding a version's own files, in its version folder (see
    /// `CORE`). `None` as for `version_folder`.
    pub fn core_folder(&self, name: &str, version_name: &str) -> Option<PathBuf> {
        Some(self.version_folder(name, version_name)?.join(CORE))
    }
}

/// Why a folder chosen for apps can't be used right now.
pub fn unavailable(location: &Path) -> String {
    format!("{} isn't there. Is its drive connected?", location.display())
}

/// Is `name` a single, ordinary file or folder name (no `/`, not `..`, ...)?
pub fn is_plain(name: &str) -> bool {
    folder_name(name) == name
}

/// Is `path` a path that stays inside the folder it's relative to: ordinary
/// names only (`bin/app`; not `/bin/app`, `../app` or `./app`)?
pub fn is_inside(path: &str) -> bool {
    !path.is_empty() && Path::new(path).components().all(|part| matches!(part, std::path::Component::Normal(_)))
}

impl App {
    /// Whether two entries are reliably the same app, or reliably
    /// different ones, going by the strongest identifier both have: the app
    /// ID, else where it's released. `None` when they don't both have
    /// either: then there's no telling (a name says nothing reliable).
    fn is_same_app(&self, other: &App) -> Option<bool> {
        if let (Some(a), Some(b)) = (&self.app_id, &other.app_id) {
            return Some(a == b);
        }
        if let (Some(a), Some(b)) = (&self.source_url, &other.source_url) {
            return Some(a.eq_ignore_ascii_case(b));
        }
        None
    }

    /// The version that runs: the pinned one, or else the newest (that
    /// isn't missing, if there is one).
    pub fn active(&self) -> Option<&Version> {
        let pinned = self.pinned_version.as_ref().and_then(|p| self.versions.iter().find(|v| v.version_name == *p));
        pinned.or_else(|| self.versions.iter().rev().find(|v| !v.missing)).or(self.versions.last())
    }

    /// The active version's file is missing (so the app can't run).
    pub fn active_missing(&self) -> bool {
        self.active().is_some_and(|v| v.missing)
    }

    /// Insert a version in age order, and remove the oldest versions beyond
    /// `limit` (`None`: no limit). Returns what happened to the new
    /// version, and the versions removed.
    ///
    /// Only versions older than the new one and the pinned one are ever
    /// removed: if making room needs more than that, it's `AtLimit`, and
    /// `self` is left unchanged.
    fn add_version(&mut self, version: Version, limit: Option<usize>) -> (Outcome, Vec<Version>) {
        // Work on a copy, and only keep it if the new version fits.
        let mut next = self.clone();
        let name = version.version_name.clone();
        // Dropping a missing version's file again restores it.
        next.versions.retain(|v| !(v.missing && v.version_name == name));
        // Goes before the first version it's older than. If it can't be
        // compared (e.g. "unversioned-..."), it counts as the newest.
        let at = next
            .versions
            .iter()
            .position(|v| version::compare(&name, &v.version_name) == Some(Ordering::Less))
            .unwrap_or(next.versions.len());
        next.versions.insert(at, version);

        // Always remove the oldest, so a version newer than the pinned one
        // (or, with nothing pinned, the newest: the active one) never is.
        let mut removed = Vec::new();
        while let Some(limit) = limit
            && next.versions.len() > limit
        {
            let oldest = &next.versions[0].version_name;
            if *oldest == name {
                return (Outcome::AtLimit { limit, pinned: None }, Vec::new());
            }
            if next.pinned_version.as_ref() == Some(oldest) {
                return (Outcome::AtLimit { limit, pinned: Some(oldest.clone()) }, Vec::new());
            }
            removed.push(next.versions.remove(0));
        }

        *self = next;
        let outcome = match self.active() {
            Some(active) if active.version_name != name => Outcome::NotActive { active: active.version_name.clone() },
            _ => Outcome::Active,
        };
        (outcome, removed)
    }
}

/// A fresh library entry for an inspected file, holding just its one version.
fn new_entry(info: &Inspection, details: &Details) -> Option<App> {
    let kind = match info.kind {
        Kind::AppImage | Kind::AppImageLegacy => AppType::AppImage,
        Kind::Elf => AppType::Program,
        Kind::Script => AppType::Script,
        Kind::Archive(_) | Kind::Folder | Kind::Other => return None,
    };
    // (Only a type 2 AppImage can be: see `appimage::unpack`.)
    let unpacked = details.unpack && info.kind == Kind::AppImage && !info.file_name.contains('/');
    // Updates from GitHub find its release's file by the pattern: the
    // AppImage's name, which its program's (`AppRun`) isn't. (A feed says
    // which file is its AppImage.)
    let from_feed = details.source_url.as_deref().is_some_and(crate::releases::names_its_file);
    let asset_pattern = match (&details.asset_pattern, unpacked && !from_feed) {
        (None, true) => Some(info.file_name.replacen(&details.version, "*", 1)),
        (pattern, _) => pattern.clone(),
    };
    Some(App {
        name: folder_name(&details.name),
        kind,
        app_id: details.app_id.clone(),
        window_class: info.meta.window_class.clone(),
        pinned_version: None,
        executable: details.executable,
        versions: vec![Version {
            version_name: folder_name(&details.version),
            file_name: if unpacked { crate::appimage::APP_RUN.to_string() } else { info.file_name.clone() },
            size: info.size,
            added: timestamp_now(),
            sha256: details.sha256.clone(),
            sha512: None,
            sha1: None,
            asset_id: None,
            unpacked,
            modified: None,
            missing: false,
        }],
        source_url: details.source_url.clone(),
        asset_pattern,
        homepage_url: details.homepage_url.clone(),
        icon_url: None,
        icon_path: None,
        icon_name: info.meta.icon_name.clone(),
        own_icon: false,
        overrides: details.overrides.clone().unwrap_or_default(),
        last_checked: None,
        retry_update: false,
        older_file: None,
        pre_releases: details.pre_releases,
        // (Programs without a window, a server say, would be in the app
        // launcher for nothing: see `Inspection::windowed`.)
        desktop_entry: details.desktop_entry.unwrap_or(kind == AppType::AppImage || info.windowed),
        keywords: details.keywords.clone(),
        open_in_terminal: false,
        unpack: unpacked,
        run_in: details.run_in.unwrap_or_default(),
        launch_options: details.launch_options.clone().unwrap_or_default(),
    })
}

/// The local time, as the library records it: `2026-11-14T15:04:05-06:00`.
pub fn timestamp_now() -> String {
    now("%Y-%m-%dT%H:%M:%S%:z")
}

/// How long ago a time the library recorded (see `timestamp_now`) was.
/// `None` if it can't be read.
pub fn time_since(timestamp: &str) -> Option<std::time::Duration> {
    let then = glib::DateTime::from_iso8601(timestamp, None).ok()?;
    let now = glib::DateTime::now_utc().ok()?;
    let microseconds = now.difference(&then).as_microseconds();
    Some(std::time::Duration::from_micros(microseconds.max(0) as u64))
}

/// The local time, formatted with a `glib::DateTime` pattern.
fn now(pattern: &str) -> String {
    let now = glib::DateTime::now_local().ok();
    now.and_then(|t| t.format(pattern).ok()).map(String::from).unwrap_or_default()
}

/// Is this version already in the library? (A missing one doesn't count:
/// adding it again restores it.)
fn has_version(app: &App, version: &Version) -> bool {
    app.versions.iter().any(|v| {
        // (Known to be different files: an app from an archive keeps its
        // program's name, and maybe its size, when just its other files change.)
        let different = matches!((&v.sha256, &version.sha256), (Some(a), Some(b)) if a != b);
        let same_file = match v.unpacked || version.unpacked {
            // (Every unpacked AppImage's program is `AppRun`: only its
            // AppImage's checksum tells.)
            true => matches!((&v.sha256, &version.sha256), (Some(a), Some(b)) if a == b),
            false => v.file_name == version.file_name && v.size == version.size && !different,
        };
        !v.missing && (v.version_name == version.version_name || same_file)
    })
}

/// Make a string safe to use as a single folder name: no `/`, no control
/// characters, not hidden, and not `.` or `..`.
pub fn folder_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c == '/' || c.is_control() { '-' } else { c })
        .take(100)
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim();
    if cleaned.is_empty() { "Unnamed".into() } else { cleaned.into() }
}
