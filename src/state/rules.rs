//! The rules for changing the library: adding a version (where it goes,
//! what the version limit removes, what's active), pinning, removing and renaming,
//! and the checks behind them.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

use gtk::glib;

use super::{Executable, ExecutableType, Overrides, RunIn, VersionLimit, State, UpdateStrategy, Version};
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
    NewExecutable,
    /// Added as a new version, and it's the active one now (it's the
    /// newest, and no version is pinned).
    Active,
    /// Added as a new version, but `active` is still the active one: it's
    /// pinned, or newer than the one added.
    NotActive { active: String },
    AlreadyKnown,
    /// Not added: the executable already has `limit` versions, and making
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
    DifferentType { file: ExecutableType, app: ExecutableType },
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
    pub entry: Executable,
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
    /// own location (see `Overrides::install_location`).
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
        }
    }
}

/// Check a name typed for an app's or a version's folder. Returns it
/// trimmed, or why it can't be used.
pub fn check_folder_name(input: &str) -> Result<String, String> {
    let name = input.trim();
    if name.is_empty() {
        return Err("Can't be empty".into());
    }
    if folder_name(name) != name {
        return Err("Can't contain “/”, start with “.”, or be over 100 characters".into());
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
    /// Returns `None` for files that aren't executables (folders, archives, ...).
    pub fn plan_update(&self, info: &Inspection, name: &str) -> Option<Plan> {
        let target = Target::VersionOf(name.to_string());
        let mut details = self.details(info, &target);
        // An update leaves the app's settings as they are.
        details.overrides = None;
        details.run_in = None;
        details.launch_options = None;
        self.plan_with(info, &details, &target)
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
            details.name = app.display_name.clone();
        }
        details.overrides = Some(app.map(|exe| exe.overridable.clone()).unwrap_or_default());
        details.run_in = Some(app.map(|exe| exe.run_in).unwrap_or_default());
        details.launch_options = Some(app.map(|exe| exe.launch_options.clone()).unwrap_or_default());
        details
    }

    /// Work out what adding this file would do, with the details chosen
    /// for it, without changing anything. Returns `None` for files that
    /// aren't executables (folders, archives, ...).
    pub fn plan_with(&self, info: &Inspection, details: &Details, target: &Target) -> Option<Plan> {
        let mut entry = new_entry(info, details)?;
        let outcome = match target {
            Target::NewApp => match self.find_app(&entry) {
                Some(existing) => Outcome::BelongsTo { app: existing.display_name.clone() },
                // A different app with the same name would share its folder.
                None if self.app(&entry.display_name).is_some() => Outcome::NameTaken,
                None => Outcome::NewExecutable,
            },
            Target::VersionOf(name) => match self.app(name) {
                None => Outcome::AppGone,
                Some(app) => {
                    // Install into the app's folder, with the same
                    // permissions as its other versions.
                    entry.display_name = app.display_name.clone();
                    entry.executable = app.executable;
                    let other = self.find_app(&entry).filter(|other| other.display_name != app.display_name);
                    let version = entry.versions[0].clone();
                    if let Some(other) = other {
                        Outcome::DifferentApp { other: Some(other.display_name.clone()) }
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
            Target::NewApp => details.overrides.as_ref().and_then(|o| o.install_location.clone()),
            Target::VersionOf(name) => Some(self.location_of(name).to_path_buf()),
        };
        let location = location.unwrap_or_else(|| self.overridable.install_location.clone());
        let destination = location
            .join(&entry.display_name)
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
        })
    }

    /// Add a planned file to the library once it's installed, applying the
    /// version limit and any settings chosen for the app. Re-checks against
    /// the current library, since other drops may have finished since the
    /// plan was made.
    pub fn commit_plan(&mut self, plan: Plan) -> Committed {
        let Plan { mut entry, overrides, run_in, launch_options, target, destination, .. } = plan;
        let version = entry.versions.remove(0);
        // Not added after all: retire just the installed file, where it was
        // installed. (Its folder may be another app's.)
        let refuse = |outcome| Committed { outcome, retired: vec![destination.clone()] };
        // Find by index rather than holding a reference: Rust won't let us
        // keep a `&mut` into `executables` while also reading `self`.
        let index = match &target {
            Target::NewApp => {
                if let Some(existing) = self.find_app(&entry) {
                    return refuse(Outcome::BelongsTo { app: existing.display_name.clone() });
                }
                if self.app(&entry.display_name).is_some() {
                    return refuse(Outcome::NameTaken);
                }
                entry.versions = vec![version];
                if let Some(overrides) = overrides {
                    entry.overridable = overrides;
                }
                if let Some(run_in) = run_in {
                    entry.run_in = run_in;
                }
                if let Some(options) = launch_options {
                    entry.launch_options = options;
                }
                self.executables.push(entry);
                return Committed { outcome: Outcome::NewExecutable, retired: Vec::new() };
            }
            Target::VersionOf(name) => match self.executables.iter().position(|exe| exe.display_name == *name) {
                Some(index) => index,
                None => return refuse(Outcome::AppGone),
            },
        };
        let existing = &self.executables[index];
        if has_version(existing, &version) {
            return Committed { outcome: Outcome::AlreadyKnown, retired: Vec::new() };
        }
        let version_limit = self.limit_with(existing, overrides.as_ref());

        let exe = &mut self.executables[index];
        let name = version.version_name.clone();
        let added = version.added.clone();
        let (outcome, removed) = exe.add_version(version, version_limit.limit());
        let display_name = exe.display_name.clone();

        if let Outcome::AtLimit { .. } = outcome {
            // Only possible if another drop got in first: the file has
            // already been installed, so retire its folder again.
            let retired = self.version_folder(&display_name, &name).into_iter().collect();
            return Committed { outcome, retired };
        }

        // Keep anything we already knew; only fill in gaps.
        exe.app_id = exe.app_id.take().or(entry.app_id);
        exe.source_url = exe.source_url.take().or(entry.source_url);
        exe.asset_pattern = exe.asset_pattern.take().or(entry.asset_pattern);
        exe.homepage_url = exe.homepage_url.take().or(entry.homepage_url);
        exe.last_updated = Some(added);
        if let Some(overrides) = overrides {
            // Where it is changes only by moving it.
            let install_location = exe.overridable.install_location.take();
            exe.overridable = Overrides { install_location, ..overrides };
        }
        if let Some(run_in) = run_in {
            exe.run_in = run_in;
        }
        if let Some(options) = launch_options {
            exe.launch_options = options;
        }

        let retired = removed.iter().filter_map(|v| self.version_folder(&display_name, &v.version_name)).collect();
        Committed { outcome, retired }
    }

    /// The app in the library this entry reliably is (see
    /// `Executable::is_same_app`), if any.
    pub fn find_app(&self, entry: &Executable) -> Option<&Executable> {
        self.executables.iter().find(|exe| exe.is_same_app(entry) == Some(true))
    }

    /// Look up an executable by its display name (which is also its folder name).
    pub fn app(&self, name: &str) -> Option<&Executable> {
        self.executables.iter().find(|exe| exe.display_name == name)
    }

    pub fn app_mut(&mut self, name: &str) -> Option<&mut Executable> {
        self.executables.iter_mut().find(|exe| exe.display_name == name)
    }

    /// How many versions this executable keeps, counting its own override.
    pub fn version_limit(&self, exe: &Executable) -> VersionLimit {
        exe.overridable.version_limit.unwrap_or(self.overridable.version_limit)
    }

    /// The version limit an executable would have with these settings of
    /// its own (`None`: the ones it has).
    fn limit_with(&self, exe: &Executable, overrides: Option<&Overrides>) -> VersionLimit {
        let own = overrides.map_or(exe.overridable.version_limit, |o| o.version_limit);
        own.unwrap_or(self.overridable.version_limit)
    }

    /// How often this executable updates on its own, counting its own override.
    pub fn update_strategy(&self, exe: &Executable) -> UpdateStrategy {
        exe.overridable.update_strategy.unwrap_or(self.overridable.update_strategy)
    }

    /// Why a newer version of this executable can't be installed, if it
    /// can't: it's at its limit, and the pinned version is its oldest, so
    /// making room would mean removing the pinned version or a newer one.
    /// (Versions older than the pinned one are removed to make room.)
    pub fn update_blocked(&self, exe: &Executable) -> Option<String> {
        if let Some(problem) = self.location_problem(&exe.display_name) {
            return Some(problem);
        }
        let limit = self.version_limit(exe).limit()?;
        let pinned = exe.pinned_version.as_ref()?;
        let oldest = exe.versions.first()?;
        (exe.versions.len() >= limit && oldest.version_name == *pinned)
            .then(|| format!("The version limit ({limit}) is reached and {pinned} is pinned"))
    }

    /// Why an executable can't keep to `version_limit`, if it can't: it
    /// already has more than that. (Lowering the limit never removes
    /// versions; the user has to choose which to remove.)
    pub fn limit_problem(&self, exe: &Executable, version_limit: VersionLimit) -> Option<String> {
        let limit = version_limit.limit()?;
        let count = exe.versions.len();
        (count > limit).then(|| {
            format!("“{}” has {count} versions. Remove some of them first to keep fewer.", exe.display_name)
        })
    }

    /// The same check for the global limit, against every executable that
    /// uses it (has no override of its own).
    pub fn global_limit_problem(&self, version_limit: VersionLimit) -> Option<String> {
        self.executables
            .iter()
            .filter(|exe| exe.overridable.version_limit.is_none())
            .max_by_key(|exe| exe.versions.len())
            .and_then(|exe| self.limit_problem(exe, version_limit))
    }

    /// The lowest global limit allowed: the most versions any executable
    /// using the global limit has.
    pub fn min_global_limit(&self) -> u32 {
        let most = self.executables.iter().filter(|exe| exe.overridable.version_limit.is_none()).map(|exe| exe.versions.len());
        most.max().unwrap_or(1).max(1) as u32
    }

    /// The folder an app's folder is in: its own location, if it has one,
    /// else the library folder. (The library folder, too, for an app that
    /// isn't in the library.)
    pub fn location_of(&self, name: &str) -> &Path {
        let own = self.app(name).and_then(|exe| exe.overridable.install_location.as_deref());
        own.unwrap_or(&self.overridable.install_location)
    }

    /// Why an app's location can't be used, if it can't: one of its own
    /// that isn't there (on a drive that isn't connected, say). The library
    /// folder is always usable: it's made when it's first needed.
    pub fn location_problem(&self, name: &str) -> Option<String> {
        let location = self.app(name)?.overridable.install_location.as_deref()?;
        (!location.is_dir()).then(|| unavailable(location))
    }

    /// The executable's folder, if its name is a plain folder name.
    pub fn app_folder(&self, name: &str) -> Option<PathBuf> {
        is_plain(name).then(|| self.location_of(name).join(name))
    }

    /// The app's data folder (see `DATA`), if its name is a plain folder name.
    pub fn data_folder(&self, name: &str) -> Option<PathBuf> {
        Some(self.app_folder(name)?.join(DATA))
    }

    /// Where a version's folder is, whether or not the names are safe (for
    /// planning; see `version_folder`).
    fn install_location_of(&self, name: &str, version: &str) -> PathBuf {
        self.location_of(name).join(name).join(VERSIONS).join(version)
    }

    /// The installed program of an app's version, if all the names are safe.
    pub fn version_file(&self, name: &str, version: &Version) -> Option<PathBuf> {
        let folder = self.core_folder(name, &version.version_name)?;
        is_inside(&version.file_name).then(|| folder.join(&version.file_name))
    }

    /// The installed file of every version of an executable.
    pub fn version_files(&self, name: &str) -> Vec<PathBuf> {
        let Some(exe) = self.app(name) else { return Vec::new() };
        exe.versions.iter().filter_map(|v| self.version_file(name, v)).collect()
    }

    /// Pin a version, so it's the one that runs even once newer ones are
    /// installed, or (`None`) unpin, so the newest runs.
    pub fn pin_version(&mut self, name: &str, version: Option<&str>) {
        if let Some(exe) = self.app_mut(name)
            && version.is_none_or(|version| exe.versions.iter().any(|v| v.version_name == version))
        {
            exe.pinned_version = version.map(str::to_string);
        }
    }

    /// Remove one version from the library. Returns its folder, for the
    /// caller to move to the Trash. The last version that isn't missing
    /// can't be removed (that's removing the app); a missing one always
    /// can. Removing the pinned version unpins, so the newest runs. An app
    /// left with no versions is removed from the library.
    pub fn remove_version(&mut self, name: &str, version: &str) -> Result<PathBuf, &'static str> {
        let folder = self.version_folder(name, version).ok_or("That version's folder name isn't safe to remove")?;
        let exe = self.app_mut(name).ok_or("That app isn't in the library")?;
        let target = exe.versions.iter().find(|v| v.version_name == version).ok_or("That version isn't in the library")?;
        if !target.missing && exe.versions.iter().filter(|v| !v.missing).count() == 1 {
            return Err("This is the app's only version; remove the app instead");
        }
        exe.versions.retain(|v| v.version_name != version);
        if exe.pinned_version.as_deref() == Some(version) {
            exe.pinned_version = None;
        }
        if exe.versions.is_empty() {
            self.executables.retain(|exe| exe.display_name != name);
        }
        Ok(folder)
    }

    /// Add a file that's already in the library folder (found by a rescan)
    /// under the app and version folders it's in. Nothing is moved, and
    /// nothing is removed for the version limit.
    pub fn adopt(&mut self, info: &Inspection, app: &str, version: &str, executable: bool) -> Option<Outcome> {
        let mut details = Details::detected(info, executable);
        details.name = app.to_string();
        details.version = version.to_string();
        let mut entry = new_entry(info, &details)?;
        // `new_entry` cleans names up; these are the folders the file is in.
        entry.display_name = app.to_string();
        entry.versions[0].version_name = version.to_string();
        let Some(exe) = self.app_mut(app) else {
            self.executables.push(entry);
            return Some(Outcome::NewExecutable);
        };
        let version = entry.versions.remove(0);
        if has_version(exe, &version) {
            return Some(Outcome::AlreadyKnown);
        }
        Some(exe.add_version(version, None).0)
    }

    /// Remove an executable and all its versions from the library. Returns
    /// its folder, for the caller to move to the Trash.
    pub fn remove_app(&mut self, name: &str) -> Option<PathBuf> {
        let folder = self.app_folder(name)?;
        let before = self.executables.len();
        self.executables.retain(|exe| exe.display_name != name);
        (self.executables.len() < before).then_some(folder)
    }

    /// Check a name the user typed for an app (`renaming`: the app's current
    /// name, if it's a rename). Returns the name to use, or why it can't be.
    pub fn check_new_name(&self, renaming: Option<&str>, input: &str) -> Result<String, String> {
        let name = input.trim();
        if name.is_empty() {
            return Err("Enter a name".into());
        }
        if folder_name(name) != name {
            return Err("Names can't contain “/”, start with “.”, or be over 100 characters".into());
        }
        if let Some(other) = self.app(name)
            && Some(other.display_name.as_str()) != renaming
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
        if let Some(exe) = self.app_mut(old) {
            exe.display_name = new.clone();
        }
        Ok(new)
    }

    /// The folder holding one version. `None` if either name isn't a plain
    /// folder name, so a hand-edited `..` in `entwine.json` can never
    /// point a deletion outside the library.
    pub fn version_folder(&self, display_name: &str, version_name: &str) -> Option<PathBuf> {
        (is_plain(display_name) && is_plain(version_name)).then(|| self.install_location_of(display_name, version_name))
    }

    /// The folder holding a version's own files, in its version folder (see
    /// `CORE`). `None` as for `version_folder`.
    pub fn core_folder(&self, display_name: &str, version_name: &str) -> Option<PathBuf> {
        Some(self.version_folder(display_name, version_name)?.join(CORE))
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

impl Executable {
    /// Whether two entries are reliably the same app, or reliably
    /// different ones, going by the strongest identifier both have: the app
    /// ID, else where it's released. `None` when they don't both have
    /// either: then there's no telling (a name says nothing reliable).
    fn is_same_app(&self, other: &Executable) -> Option<bool> {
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
fn new_entry(info: &Inspection, details: &Details) -> Option<Executable> {
    let kind = match info.kind {
        Kind::AppImage | Kind::AppImageLegacy => ExecutableType::AppImage,
        Kind::Elf => ExecutableType::Elf,
        Kind::Script => ExecutableType::Script,
        Kind::Archive(_) | Kind::Folder | Kind::Other => return None,
    };
    let timestamp = timestamp_now();
    Some(Executable {
        display_name: folder_name(&details.name),
        kind,
        app_id: details.app_id.clone(),
        pinned_version: None,
        executable: details.executable,
        versions: vec![Version {
            version_name: folder_name(&details.version),
            file_name: info.file_name.clone(),
            size: info.size,
            added: timestamp.clone(),
            sha256: None,
            asset_id: None,
            missing: false,
        }],
        source_url: details.source_url.clone(),
        asset_pattern: details.asset_pattern.clone(),
        homepage_url: details.homepage_url.clone(),
        overridable: details.overrides.clone().unwrap_or_default(),
        // No embedded icon? A GitHub owner's avatar is better than nothing.
        icon_url: match (&info.meta.icon, &details.source_url) {
            (None, Some(url)) => crate::inspect::github_avatar(url),
            _ => None,
        },
        last_updated: Some(timestamp),
        last_checked: None,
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
fn has_version(exe: &Executable, version: &Version) -> bool {
    exe.versions.iter().any(|v| {
        !v.missing
            && (v.version_name == version.version_name || (v.file_name == version.file_name && v.size == version.size))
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
