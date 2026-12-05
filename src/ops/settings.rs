//! Settings: the library's (Preferences) and each app's own, and syncing
//! the system with the preferences that reach outside Entwine's own
//! files.

use super::*;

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
    /// "Show in app launcher": its desktop entry (see `desktop_entry`).
    DesktopEntry(bool),
    /// Its desktop entry opens a terminal to run it in.
    Terminal(bool),
    /// Words it's found by in the app launcher (see `App::keywords`).
    Keywords(Vec<String>),
    /// Its AppImages are unpacked (see `App::unpack`). Turning it on
    /// unpacks only the versions added from then on: `unpack_versions`
    /// does the rest.
    Unpack(bool),
    /// Updates from its repository's releases include pre-releases (see
    /// `App::pre_releases`).
    PreReleases(bool),
    /// Its icon (see `files::icon_file`).
    Icon(IconChoice),
}

/// What an app's icon is: one of these, never two at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconChoice {
    /// The icon theme's that its files name (see `App::icon_name`), if it
    /// has it, else as `Own`: what an app has to start with.
    Theme,
    /// The one each version came with (an AppImage's), else as `Theme`.
    Own,
    /// An image, the same for every version: as saved (see
    /// `files::icon_image`), and the web address it came from, if it did
    /// (see `App::icon_url`).
    Image { bytes: Vec<u8>, url: Option<String> },
    /// A file among each version's own (see `App::icon_path`).
    FromFiles(String),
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
            Setting::DesktopEntry(_) => "desktop entry",
            Setting::Terminal(_) => "whether it opens in a terminal",
            Setting::Keywords(_) => "search keywords",
            Setting::Unpack(_) => "whether its AppImages are unpacked",
            Setting::PreReleases(_) => "whether its updates include pre-releases",
            Setting::Icon(_) => "icon",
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
    // "Version limit for “Foo”" (not “Foo”'s version limit).
    let what = {
        let setting = setting.name();
        let mut chars = setting.chars();
        let first = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
        format!("{first}{} for “{name}”", chars.as_str())
    };
    let setting_kind = SettingKind::of(&setting);
    let app = state.app(name).ok_or_else(|| not_in_library(name))?;
    let mut done = Done::new(match &setting {
        Setting::VersionLimit(None) => format!("“{name}” now has the library's version limit ({})", state.defaults.version_limit.label().to_lowercase()),
        Setting::AutoUpdate(None) => format!("“{name}” now has the library's Auto update ({})", state.defaults.auto_update.label().to_lowercase()),
        Setting::VersionLimit(Some(VersionLimit::Unlimited)) => format!("“{name}” has no version limit now: it keeps every version"),
        Setting::VersionLimit(Some(limit)) => format!("{what} is now {}", limit.label()),
        Setting::AutoUpdate(Some(auto)) => match releases::Source::of(app) {
            Ok(_) => format!("{what} is now {}", auto.label().to_lowercase()),
            Err(why) => format!("{what} is now {}, though it can't update yet: {}", auto.label().to_lowercase(), lower_first(why)),
        },
        Setting::Executable(true) => format!("“{name}” may run as a program now"),
        Setting::Executable(false) => format!("“{name}” may no longer run as a program"),
        Setting::RunIn(run_in) => format!("“{name}” now runs in {}", match run_in {
            RunIn::Home => "the home folder",
            RunIn::Data => "its data folder",
            RunIn::Version => "its version's own folder",
        }),
        Setting::LaunchOptions(options) if options.is_empty() => format!("“{name}” has no launch options now"),
        Setting::LaunchOptions(options) => format!("{what} are now: {options}"),
        Setting::Source(Some(value)) | Setting::Pattern(Some(value)) | Setting::Homepage(Some(value)) => format!("{what} is now {value}"),
        Setting::Source(None) | Setting::Pattern(None) | Setting::Homepage(None) => format!("“{name}” has no {} now", setting.name()),
        // An entry it made itself is left to it either way.
        Setting::DesktopEntry(on) => match (crate::desktop_entry::status(state, app), on) {
            (crate::desktop_entry::Status::Apps { file, .. }, true) => format!("“{name}” made its own desktop entry ({file}), so Entwine doesn't create one"),
            (crate::desktop_entry::Status::Apps { file, .. }, false) => format!("“{name}” made its own desktop entry ({file}); Entwine leaves it as it is"),
            (_, true) => format!("Created a desktop entry for “{name}”"),
            (_, false) => format!("Removed the desktop entry for “{name}”"),
        },
        Setting::Terminal(true) => format!("“{name}” opens in a terminal now"),
        Setting::Terminal(false) => format!("“{name}” no longer opens in a terminal"),
        Setting::Keywords(words) if words.is_empty() => format!("“{name}” has no search keywords now"),
        Setting::Keywords(words) => format!("{what} are now: {}", words.join(", ")),
        Setting::Unpack(true) => format!("New versions of “{name}” are unpacked now"),
        Setting::Unpack(false) => {
            format!("New versions of “{name}” stay AppImages now, unless they can't run here as they are; those unpacked stay unpacked")
        }
        Setting::PreReleases(true) => format!("Updates of “{name}” include pre-releases now"),
        Setting::PreReleases(false) => {
            format!("Updates of “{name}” are full releases only now (a pre-release it has stays, until a newer full release replaces it)")
        }
        Setting::Icon(IconChoice::Own) => {
            let has_own = app.active().and_then(|v| state.version_folder(name, &v.version_name)).and_then(|folder| files::find_version_icon(&folder)).is_some();
            match files::themed_name(app) {
                Some(icon) if !has_own => format!("“{name}” has no icon of its own, so it shows the icon theme's “{icon}”"),
                _ => format!("“{name}” shows its own icon now"),
            }
        }
        Setting::Icon(IconChoice::Theme) => match app.icon_name.as_deref().filter(|icon| crate::icon_theme::has(icon)) {
            Some(icon) => format!("“{name}” shows the icon theme's “{icon}” now"),
            None => format!("“{name}” shows its own icon now: the icon theme hasn't got one its files name"),
        },
        Setting::Icon(IconChoice::Image { .. }) => format!("“{name}” shows the chosen image as its icon now, in every version"),
        Setting::Icon(IconChoice::FromFiles(path)) => format!("“{name}” shows {path}, from each version's own files, as its icon now"),
        Setting::AddAction(_) | Setting::MakeExecutable(_) | Setting::LibraryLayout(_) | Setting::AddToPath(_) => unreachable!("not an app's"),
    });
    let app_folder = state.app_folder(name);
    // Checked before anything changes.
    match &setting {
        Setting::VersionLimit(limit) => {
            if let Some(problem) = state.limit_problem(app, limit.unwrap_or(state.defaults.version_limit)) {
                return Err(problem);
            }
        }
        Setting::LaunchOptions(options) => crate::launch::check(options).map_err(|e| format!("Launch options: {e}"))?,
        Setting::Unpack(_) if app.kind != state::AppType::AppImage => return Err(format!("“{name}” isn't an AppImage, so there's nothing to unpack")),
        Setting::Icon(IconChoice::Image { bytes, .. }) if files::icon_image(bytes).is_none() => {
            return Err("That isn't an image that can be used as an icon".into());
        }
        Setting::Icon(IconChoice::FromFiles(path)) => {
            if !files::is_inner_path(path) {
                return Err(format!("{path} isn't a path within its versions' folders"));
            }
            let found = app.versions.iter().any(|v| state.core_folder(name, &v.version_name).and_then(|core| files::file_within(&core, path)).is_some());
            if !found {
                return Err(format!("There's no {path} among the files of any version of “{name}”"));
            }
        }
        Setting::Icon(_) if app_folder.is_none() => return Err("Its folder name isn't safe to use".into()),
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
        // Any page of a repository means the repository.
        Setting::Source(url) => app.source_url = url.map(|url| releases::source_address(&url).unwrap_or(url)),
        Setting::Pattern(pattern) => app.asset_pattern = pattern,
        Setting::Homepage(url) => app.homepage_url = url,
        Setting::DesktopEntry(on) => app.desktop_entry = on,
        Setting::Terminal(on) => app.open_in_terminal = on,
        Setting::Keywords(words) => app.keywords = crate::state::merge_keywords([words]),
        Setting::Unpack(on) => app.unpack = on,
        Setting::PreReleases(on) => app.pre_releases = on,
        Setting::Icon(choice) => {
            // The image chosen for every version is kept in its folder.
            let folder = app_folder.unwrap_or_default();
            let saved = match &choice {
                IconChoice::Image { bytes, .. } => files::save_icon(&folder, bytes),
                IconChoice::Theme | IconChoice::Own | IconChoice::FromFiles(_) => files::remove_icon(&folder),
            };
            saved.map_err(|e| format!("Couldn't change the icon of “{name}”: {e}"))?;
            app.own_icon = matches!(choice, IconChoice::Own);
            (app.icon_url, app.icon_path) = match choice {
                IconChoice::Theme | IconChoice::Own => (None, None),
                IconChoice::Image { url, .. } => (url, None),
                IconChoice::FromFiles(path) => (None, Some(path)),
            };
        }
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
        match crate::schedule::sync(state) {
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
        match crate::on_path::sync(state) {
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
    let timer = crate::schedule::status(state);
    let auto_update = timer.fixable(wanted).then_some(match wanted && !timer.set_up {
        true => AutoUpdateSync::Enable,
        false => AutoUpdateSync::Sync,
    });
    OutOfSync { auto_update, command_line: crate::on_path::status(state).fixable(state.add_to_path) }
}

/// Bring the system in sync with the preferences, as `out_of_sync` finds
/// it: set the timer up or take it away, and make or remove the link.
pub fn sync_preferences(state: &State) -> Done {
    let mut changes = Vec::new();
    let mut problems = Vec::new();
    for result in [crate::schedule::sync(state), crate::on_path::sync(state)] {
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

/// "It has…" as "it has…", to go on from a colon.
pub(crate) fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_lowercase().chain(chars).collect()).unwrap_or_default()
}
