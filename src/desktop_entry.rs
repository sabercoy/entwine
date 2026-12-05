//! Apps' desktop entries: the `.desktop` files in `~/.local/share/applications`
//! that the desktop's app launcher lists (GNOME's app grid, KDE's
//! application launcher...).
//!
//! - Entwine makes an entry for an app whose "Show in app launcher" is on
//!   (see `App::desktop_entry`), unless there's one for it already. It's named
//!   `<appId>.desktop` when the app has an app ID (the desktop matches an
//!   app's windows to the entry of that name, so they're grouped under it
//!   in the dock), else `entwine-<name>.desktop`, and marked as Entwine's
//!   (`X-Entwine-App`). It's kept in step with the app: its active version,
//!   name, icon, Run in and launch options. It's removed when the switch is
//!   turned off, or the app is removed.
//! - An entry the app made itself (some AppImages do, when they run) wins:
//!   Entwine removes its own, so the launcher never lists it twice. Entwine changes
//!   the app's entry only to keep its paths into the app's folder right,
//!   when the active version changes or the app moves, and marks that it
//!   did (`X-Entwine-Changed-Exec`: what it was before).
//!
//! `sync` does all this, and runs after every change to the library and
//! at every check of it (see `ops::rescan`).

use std::path::{Path, PathBuf};

use gtk::{gdk_pixbuf, glib};

use crate::files;
use crate::launch::PLACEHOLDER;
use crate::state::{ASSETS, App, AppType, RunIn, State};

/// Marks an entry Entwine made, with its app's name.
const OWNER: &str = "X-Entwine-App";
/// The app's folder, in an entry Entwine made: so one whose app isn't in
/// the library is only removed once its folder is gone too (see `sync`).
const FOLDER: &str = "X-Entwine-Folder";
/// Marks an app's own entry that Entwine changed, with its `Exec` before.
const CHANGED: &str = "X-Entwine-Changed-Exec";
const GROUP: &str = "Desktop Entry";
/// An AppImage's own `.desktop` file, kept in its version's `assets`
/// folder (see `packaged`).
pub const PACKAGED: &str = "app.desktop";

/// `~/.local/share/applications`.
pub fn applications_folder() -> PathBuf {
    // Tests make entries too, but never among the real ones (see `state::file_path`).
    if cfg!(test) {
        return crate::state::file_path().with_file_name("applications");
    }
    glib::user_data_dir().join("applications")
}

/// Which desktop entry an app has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    None,
    /// The entry Entwine made (its file name).
    Entwines(String),
    /// One the app made itself (its file name), and whether Entwine has
    /// changed it (see `CHANGED`).
    Apps { file: String, changed: bool },
}

/// Which desktop entry an app has now.
pub fn status(state: &State, app: &App) -> Status {
    status_in(&read_entries(), state, app)
}

/// How `sync` went.
#[derive(Debug, Default)]
pub struct Synced {
    /// Whether any entry was made, changed or removed.
    pub changed: bool,
    pub problems: Vec<String>,
}

/// Bring the desktop entries in step with the library (see the module's notes).
pub fn sync(state: &State) -> Synced {
    let folder = applications_folder();
    let entries = read_entries();
    let mut synced = Synced::default();
    let mut link_types = false;
    // Entwine's entries still wanted (the rest are removed below).
    let mut keep: Vec<PathBuf> = Vec::new();
    for app in &state.apps {
        let Some(app_folder) = state.app_folder(&app.name) else { continue };
        let ours = || entries.iter().filter(|e| e.owner.as_deref() == Some(app.name.as_str())).map(|e| e.path.clone());
        // On a drive that isn't connected: left as it is until it's back.
        if state.location_problem(&app.name).is_some() {
            keep.extend(ours());
            continue;
        }
        let theirs: Vec<&Entry> = entries.iter().filter(|e| e.is_apps(app, &app_folder)).collect();
        if !theirs.is_empty() {
            // The app's own wins (Entwine's go, below), kept pointing at the
            // active version.
            let Some(active) = active_file(state, app) else { continue };
            for entry in theirs {
                let repointed = edit_exec_paths(&entry.text, &app_folder, |path| {
                    (Path::new(path).starts_with(app_folder.join(crate::state::VERSIONS)) && Path::new(path) != active)
                        .then(|| active.display().to_string())
                });
                if let Some(text) = repointed {
                    write(&entry.path, &text, &mut synced);
                    link_types |= entry.has_link_types();
                }
            }
            continue;
        }
        if !app.desktop_entry {
            continue;
        }
        match build(state, app) {
            Ok(Some(text)) => {
                let path = folder.join(file_name_for(app));
                match entries.iter().find(|e| e.path == path) {
                    // Someone else's, by the same name (it doesn't run this app).
                    Some(entry) if entry.owner.is_none() => {
                        synced.problems.push(format!(
                            "No desktop entry was made for “{}”: there's already a desktop entry file named {} that isn't Entwine's",
                            app.name,
                            file_name_for(app)
                        ));
                        continue;
                    }
                    Some(entry) if entry.text == text => {}
                    _ => {
                        write(&path, &text, &mut synced);
                        link_types |= text.contains("\nMimeType=");
                    }
                }
                keep.push(path);
            }
            // Its active version isn't there: left as it is.
            Ok(None) => keep.extend(ours()),
            Err(why) => synced.problems.push(format!("Couldn't make the desktop entry for “{}”: {why}", app.name)),
        }
    }
    for entry in entries.iter().filter(|e| e.owner.is_some() && !keep.contains(&e.path)) {
        let owner = entry.owner.as_deref().unwrap_or_default();
        // An app not in the library whose folder is still there: kept. (The
        // library may just not have loaded; its files say it's still around.)
        if state.app(owner).is_none() && entry.own_folder.as_ref().is_some_and(|folder| folder.exists()) {
            continue;
        }
        match std::fs::remove_file(&entry.path) {
            Ok(()) => {
                synced.changed = true;
                link_types |= entry.has_link_types();
            }
            Err(e) => synced.problems.push(format!("Couldn't remove the desktop entry {}: {e}", entry.path.display())),
        }
    }
    // Launchers keep a list of which entries open which links and files.
    if link_types && !cfg!(test) {
        let _ = std::process::Command::new("update-desktop-database").arg(&folder).status();
    }
    synced
}

/// An app's folder moved, or was renamed, from `from` to `to`: point the
/// app's own entries there (Entwine's are made anew by `sync`).
pub fn moved(from: &Path, to: &Path) -> Vec<String> {
    let mut synced = Synced::default();
    let prefix = format!("{}/", from.display());
    for entry in read_entries().iter().filter(|e| e.owner.is_none() && e.runs_from(from)) {
        let edited = edit_exec_paths(&entry.text, from, |path| {
            Some(format!("{}/{}", to.display(), path.strip_prefix(&prefix)?))
        });
        if let Some(text) = edited {
            write(&entry.path, &text, &mut synced);
        }
    }
    synced.problems
}

/// An app is being removed: move the app's own entries Entwine changed to
/// the Trash too (they run only its files). Its own that Entwine never
/// changed stay. (Entwine's own are removed by `sync`.)
pub fn removing(state: &State, app: &App) -> Vec<String> {
    let Some(folder) = state.app_folder(&app.name) else { return Vec::new() };
    let mut problems = Vec::new();
    for entry in read_entries().iter().filter(|e| e.is_apps(app, &folder) && e.changed) {
        if let Err(e) = files::trash(&entry.path) {
            problems.push(format!("Couldn't move the desktop entry {} to the Trash: {}", entry.path.display(), e.message()));
        }
    }
    problems
}

/// A `.desktop` file in `applications_folder()`.
struct Entry {
    path: PathBuf,
    text: String,
    /// The app's name, in an entry Entwine made.
    owner: Option<String>,
    /// The app's folder, in an entry Entwine made.
    own_folder: Option<PathBuf>,
    /// An app's own entry that Entwine changed.
    changed: bool,
}

impl Entry {
    fn file_name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// Whether it starts anything in `folder`.
    fn runs_from(&self, folder: &Path) -> bool {
        let prefix = format!("{}/", folder.display());
        exec_values(&self.text).any(|value| value.contains(&prefix))
    }

    /// Whether it's one the app made for itself: by its app ID's name, or
    /// starting something in its folder.
    fn is_apps(&self, app: &App, folder: &Path) -> bool {
        self.owner.is_none() && (app_id_file(app).is_some_and(|name| self.file_name() == name) || self.runs_from(folder))
    }

    /// Whether it says which links or files it opens.
    fn has_link_types(&self) -> bool {
        self.text.contains("\nMimeType=")
    }
}

fn read_entries() -> Vec<Entry> {
    let Ok(dir) = std::fs::read_dir(applications_folder()) else { return Vec::new() };
    let mut entries: Vec<Entry> = dir
        .filter_map(Result::ok)
        .map(|item| item.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "desktop") && path.is_file())
        .filter(|path| !path.file_name().unwrap_or_default().to_string_lossy().starts_with('.'))
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            let file = glib::KeyFile::new();
            file.load_from_data(&text, glib::KeyFileFlags::NONE).ok()?;
            let get = |key: &str| file.string(GROUP, key).ok().map(String::from);
            Some(Entry { owner: get(OWNER), own_folder: get(FOLDER).map(PathBuf::from), changed: get(CHANGED).is_some(), path, text })
        })
        .collect();
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
}

fn status_in(entries: &[Entry], state: &State, app: &App) -> Status {
    let Some(folder) = state.app_folder(&app.name) else { return Status::None };
    if let Some(entry) = entries.iter().find(|e| e.is_apps(app, &folder)) {
        return Status::Apps { file: entry.file_name(), changed: entry.changed };
    }
    match entries.iter().find(|e| e.owner.as_deref() == Some(app.name.as_str())) {
        Some(entry) => Status::Entwines(entry.file_name()),
        None => Status::None,
    }
}

/// `<appId>.desktop`, if the app has an app ID fit for a file name.
fn app_id_file(app: &App) -> Option<String> {
    let id = app.app_id.as_deref()?;
    let fit = !id.is_empty() && !id.starts_with('.') && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    fit.then(|| format!("{id}.desktop"))
}

/// The name of the entry Entwine makes for an app.
fn file_name_for(app: &App) -> String {
    app_id_file(app).unwrap_or_else(|| {
        let name: String = app.name.chars().map(|c| if c.is_ascii_alphanumeric() || "_-".contains(c) { c } else { '-' }).collect();
        format!("entwine-{name}.desktop")
    })
}

/// The active version's file, if it's there.
fn active_file(state: &State, app: &App) -> Option<PathBuf> {
    let version = app.active().filter(|v| !v.missing)?;
    state.version_file(&app.name, version)
}

/// Write an entry, in one go (a launcher never reads half of one).
fn write(path: &Path, text: &str, synced: &mut Synced) {
    let folder = path.parent().unwrap_or(Path::new("."));
    let tmp = folder.join(format!(".{}.entwine-tmp", path.file_name().unwrap_or_default().to_string_lossy()));
    let result = std::fs::create_dir_all(folder).and_then(|()| std::fs::write(&tmp, text)).and_then(|()| std::fs::rename(&tmp, path));
    match result {
        Ok(()) => synced.changed = true,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            synced.problems.push(format!("Couldn't write the desktop entry {}: {e}", path.display()));
        }
    }
}

/// The entry Entwine makes for an app. `None` if there's nothing to run
/// (its active version's file isn't there).
fn build(state: &State, app: &App) -> Result<Option<String>, String> {
    let Some(program) = active_file(state, app) else { return Ok(None) };
    let version = app.active().ok_or("It has no versions")?;
    let unsafe_name = || "Its folder name isn't safe to use".to_string();
    let app_folder = state.app_folder(&app.name).ok_or_else(unsafe_name)?;
    let version_folder = state.version_folder(&app.name, &version.version_name).ok_or_else(unsafe_name)?;

    // An AppImage's own entry, as it's packaged, or one beside a program
    // (Blender's `blender.desktop`): what it opens, its categories and
    // actions, and what its window's called, so the desktop shows its icon
    // for the window, come along.
    let file = glib::KeyFile::new();
    let own = match app.kind {
        AppType::AppImage => packaged(&version_folder, &program),
        AppType::Program | AppType::Script => beside(&program),
    };
    if let Some(text) = own {
        let _ = file.load_from_data(&text, glib::KeyFileFlags::KEEP_TRANSLATIONS);
    }
    let packaged_name = file.string(GROUP, "Name").ok().map(String::from);
    // Files or links it's given, as its packaged entry hands them on.
    let field = file.string(GROUP, "Exec").ok().and_then(|exec| field_code(&exec));
    for key in ["TryExec", "DBusActivatable", "Exec", "Icon", "Terminal", "Path", OWNER, FOLDER, CHANGED] {
        let _ = file.remove_key(GROUP, key);
    }
    // Named otherwise in the library: its translated names would show
    // instead. (Its own name stays findable, below.)
    let renamed = packaged_name.as_deref().filter(|packaged| *packaged != app.name);
    if renamed.is_some() {
        let keys = file.keys(GROUP).unwrap_or_default();
        for key in keys.iter().filter(|key| key.starts_with("Name[")) {
            let _ = file.remove_key(GROUP, key);
        }
    }
    // Searched for besides its name: its own keywords, the name it came
    // with, and the user's. Also in each language its keywords are in
    // (those are used in place of the plain ones there).
    let added: Vec<String> = crate::state::merge_keywords([renamed.map(String::from).into_iter().collect(), app.keywords.clone()]);
    let keys = file.keys(GROUP).unwrap_or_default();
    let mut keyword_keys: Vec<String> = keys.iter().map(|key| key.to_string()).filter(|key| key.starts_with("Keywords[")).collect();
    keyword_keys.insert(0, "Keywords".into());
    for key in keyword_keys {
        let own: Vec<String> = file.string(GROUP, &key).map(|list| list.split(';').map(String::from).collect()).unwrap_or_default();
        let keywords = crate::state::merge_keywords([own, added.clone()]);
        if keywords.is_empty() {
            continue;
        }
        // (A list, as the spec writes it: each ending with `;`.)
        let list: String = keywords.iter().map(|word| format!("{};", word.replace('\\', "\\\\").replace(';', "\\;"))).collect();
        file.set_value(GROUP, &key, &list);
    }
    file.set_string(GROUP, "Type", "Application");
    file.set_string(GROUP, "Name", &app.name);
    let folders = crate::launch::Folders::of(state, app).ok_or_else(unsafe_name)?;
    // As for Run in, below.
    let _ = folders.make_data_folder(&app.launch_options);
    file.set_string(GROUP, "Exec", &exec(app, &program, &[], field.as_deref(), &folders));
    // With no icon file, the icon theme's, by the name its files gave, if
    // the theme has one; else a generic one.
    let icon = match files::icon_file(state, app, &version.version_name) {
        Some(icon) => launcher_icon(&app_folder, icon).display().to_string(),
        None => {
            remove_launcher_icons(&app_folder, None);
            files::themed_name(app).unwrap_or(kind_icon(app)).to_string()
        }
    };
    file.set_string(GROUP, "Icon", &icon);
    file.set_boolean(GROUP, "Terminal", app.open_in_terminal);
    // What its window's called, where its packaged entry has it wrong.
    if let Some(class) = &app.window_class {
        file.set_string(GROUP, "StartupWMClass", class);
    }
    let run_in = match app.run_in {
        RunIn::Home => None,
        RunIn::Data => state.data_folder(&app.name),
        RunIn::Version => state.core_folder(&app.name, &version.version_name),
    };
    if let Some(folder) = run_in {
        // The data folder is made when it's first needed: now.
        let _ = std::fs::create_dir_all(&folder);
        file.set_string(GROUP, "Path", &folder.display().to_string());
    }

    // Its actions (a right-click's "New Window", say) start its program
    // the same way, with their own arguments.
    let actions: Vec<String> = file.string_list(GROUP, "Actions").map(|list| list.iter().map(|s| s.to_string()).collect()).unwrap_or_default();
    let mut kept = Vec::new();
    for action in actions {
        let group = format!("Desktop Action {action}");
        let args = file.string(&group, "Exec").ok().and_then(|exec| glib::shell_parse_argv(exec.as_str()).ok());
        match args {
            Some(args) if !args.is_empty() => {
                let args: Vec<String> = args[1..].iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
                let (field, args): (Vec<String>, Vec<String>) = args.into_iter().partition(|arg| is_field_code(arg));
                file.set_string(&group, "Exec", &exec(app, &program, &args, field.first().map(String::as_str), &folders));
                kept.push(action);
            }
            _ => {
                let _ = file.remove_group(&group);
            }
        }
    }
    if kept.is_empty() {
        let _ = file.remove_key(GROUP, "Actions");
    } else {
        // (A list, as the spec writes it: each ending with `;`.)
        file.set_value(GROUP, "Actions", &format!("{};", kept.join(";")));
    }

    file.set_string(GROUP, OWNER, &app.name);
    file.set_string(GROUP, FOLDER, &app_folder.display().to_string());
    Ok(Some(file.to_data().to_string()))
}

/// The icon for an app's desktop entry: a copy of `icon`, kept in the
/// app's `assets` folder as `launcher-icon-<fingerprint>.<ext>`, named by
/// what's in it, so a changed icon has a new path. (GNOME Shell keeps an
/// icon it's loaded by its path: given the same path, it would show the
/// old one until the user logs out.) Launchers squeeze an icon into a
/// square, so one that isn't (a wide logo, say) is copied as a square PNG,
/// centered in transparent space. `icon` itself if no copy can be made.
fn launcher_icon(app_folder: &Path, icon: PathBuf) -> PathBuf {
    let Some((_, width, height)) = gdk_pixbuf::Pixbuf::file_info(&icon) else { return icon };
    let square = width == height || width <= 0 || height <= 0;
    let made = if square {
        let ext = icon.extension().map(|ext| ext.to_string_lossy().to_lowercase()).unwrap_or_else(|| "png".into());
        std::fs::read(&icon).ok().map(|bytes| (bytes, ext))
    } else {
        let size = crate::state::ICON_PIXELS as i32;
        (|| -> Option<Vec<u8>> {
            let image = gdk_pixbuf::Pixbuf::from_file_at_scale(&icon, size, size, true).ok()?;
            let canvas = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, true, 8, size, size)?;
            canvas.fill(0);
            let (w, h) = (image.width().min(size), image.height().min(size));
            image.copy_area(0, 0, w, h, &canvas, (size - w) / 2, (size - h) / 2);
            canvas.save_to_bufferv("png", &[]).ok()
        })()
        .map(|bytes| (bytes, "png".to_string()))
    };
    let Some((bytes, ext)) = made else { return icon };
    let sum = glib::compute_checksum_for_data(glib::ChecksumType::Sha256, &bytes).map(|sum| sum.to_string()).unwrap_or_default();
    let assets = app_folder.join(ASSETS);
    let copy = assets.join(format!("{LAUNCHER_ICON}-{}.{ext}", &sum[..sum.len().min(12)]));
    // Written only when it's new: it's made again at every sync.
    if !copy.exists() && std::fs::create_dir_all(&assets).and_then(|()| std::fs::write(&copy, &bytes)).is_err() {
        return icon;
    }
    remove_launcher_icons(app_folder, Some(&copy));
    copy
}

/// What an app's launcher icon copies are called (see `launcher_icon`).
const LAUNCHER_ICON: &str = "launcher-icon";

/// Remove an app's launcher icon copies (see `launcher_icon`), but `keep`.
fn remove_launcher_icons(app_folder: &Path, keep: Option<&Path>) {
    for entry in std::fs::read_dir(app_folder.join(ASSETS)).into_iter().flatten().filter_map(Result::ok) {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with(LAUNCHER_ICON) && Some(path.as_path()) != keep {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The theme's icon for an app's kind, for an app with no icon of its own.
pub fn kind_icon(app: &App) -> &'static str {
    match app.kind {
        AppType::Script => "text-x-script",
        AppType::AppImage | AppType::Program => "application-x-executable",
    }
}

/// An AppImage's own `.desktop` file, as packaged: kept in its version's
/// `assets` folder once it's read, so it's read from the AppImage once.
/// An unpacked one's is at the top of its folder, beside its `AppRun`.
fn packaged(version_folder: &Path, program: &Path) -> Option<String> {
    let kept = version_folder.join(ASSETS).join(PACKAGED);
    if let Ok(text) = std::fs::read_to_string(&kept) {
        return Some(text);
    }
    let unpacked = || {
        let mut found: Vec<PathBuf> = std::fs::read_dir(program.parent()?)
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "desktop") && path.is_file())
            .collect();
        found.sort();
        std::fs::read_to_string(found.first()?).ok()
    };
    let text = crate::appimage::read_desktop_entry(program).or_else(unpacked)?;
    if std::fs::create_dir_all(version_folder.join(ASSETS)).is_ok() {
        let _ = std::fs::write(&kept, &text);
    }
    Some(text)
}

/// A program's own `.desktop` file, beside it, as some come with (Blender's
/// `blender.desktop`): see `own_entry`. Its text.
fn beside(program: &Path) -> Option<String> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(program.parent()?)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "desktop") && path.is_file())
        .collect();
    found.sort();
    own_entry(found, &program.file_name()?.to_string_lossy()).map(|(_, text)| text)
}

/// Of `.desktop` files (`found`, likeliest first), a program's own: the
/// application one whose `Exec` runs `program` (a file name), else the
/// only application one there is. (Of several that don't, none: one of
/// them, an uninstaller's say, would give the app its name and files.)
/// Its path and its text.
pub fn own_entry(found: impl IntoIterator<Item = PathBuf>, program: &str) -> Option<(PathBuf, String)> {
    let entries: Vec<(PathBuf, String, glib::KeyFile)> = found
        .into_iter()
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            let file = glib::KeyFile::new();
            file.load_from_data(&text, glib::KeyFileFlags::NONE).ok()?;
            (file.string(GROUP, "Type").ok()?.as_str() == "Application").then_some((path, text, file))
        })
        .collect();
    let runs_it = |file: &glib::KeyFile| {
        let exec = file.string(GROUP, "Exec").ok();
        let first = exec.as_deref().and_then(|exec| exec.split_whitespace().next()).map(|word| word.trim_matches('"').to_string());
        first.is_some_and(|first| Path::new(&first).file_name().is_some_and(|name| name.to_string_lossy() == program))
    };
    let chosen = match entries.iter().position(|(_, _, file)| runs_it(file)) {
        Some(at) => at,
        None if entries.len() == 1 => 0,
        None => return None,
    };
    entries.into_iter().nth(chosen).map(|(path, text, _)| (path, text))
}

/// How the desktop would start an app whose desktop entry runs it in a
/// terminal (see `App::open_in_terminal`), with `args` after its program:
/// for Entwine's own Launch, so it opens in a terminal the same way, the
/// one the desktop picks. `folder`: where it runs (see `RunIn`).
pub fn in_terminal(state: &State, app: &App, program: &Path, args: &[String], folder: &Path) -> Result<gio_unix::DesktopAppInfo, String> {
    let folders = crate::launch::Folders::of(state, app).ok_or("Its folder name isn't safe to use")?;
    let file = glib::KeyFile::new();
    file.set_string(GROUP, "Type", "Application");
    file.set_string(GROUP, "Name", &app.name);
    file.set_string(GROUP, "Exec", &exec(app, program, args, None, &folders));
    file.set_boolean(GROUP, "Terminal", true);
    file.set_string(GROUP, "Path", &folder.display().to_string());
    gio_unix::DesktopAppInfo::from_keyfile(&file).ok_or_else(|| format!("Couldn't start “{}” in a terminal", app.name))
}

/// `%f`, `%F`, `%u` or `%U`: where a launcher puts the files or links an
/// app is opened with.
fn is_field_code(word: &str) -> bool {
    matches!(word, "%f" | "%F" | "%u" | "%U")
}

/// The field code an `Exec` ends with, if any.
fn field_code(exec: &str) -> Option<String> {
    exec.split_whitespace().find(|word| is_field_code(word)).map(String::from)
}

/// The `Exec` that starts `program` the way Entwine launches it: with its
/// launch options, and (`open_in_terminal`) keeping the terminal open
/// once it ends. `args` go right after the program, then the files or
/// links it's opened with (`field`). `folders`: what the launch options'
/// variables name.
fn exec(app: &App, program: &Path, args: &[String], field: Option<&str>, folders: &crate::launch::Folders) -> String {
    let options = app.launch_options.trim();
    let mut words: Vec<String> = if options.is_empty() && !app.open_in_terminal {
        folders.program_words(program, args).iter().map(|word| exec_quote(&word.to_string_lossy())).collect()
    } else {
        // As `launch::command` runs it: by `sh`, with the files or links
        // handed on after the program ("$@").
        let quote = |word: &str| glib::shell_quote(word).to_string_lossy().into_owned();
        let mut command = std::iter::once(quote(&program.display().to_string())).chain(args.iter().map(|arg| quote(arg))).collect::<Vec<_>>();
        command.push("\"$@\"".into());
        let command = command.join(" ");
        let mut script = if options.contains(PLACEHOLDER) {
            options.replace(PLACEHOLDER, &command)
        } else if options.is_empty() {
            command
        } else {
            format!("{command} {options}")
        };
        if app.open_in_terminal {
            script = format!("{script}; status=$?; echo; echo 'Press Enter to close'; read -r line; exit $status");
        }
        let script = folders.set_in(options, script);
        ["/bin/sh", "-c", &script, "sh"].iter().map(|word| exec_quote(word)).collect()
    };
    words.extend(field.map(String::from));
    words.join(" ")
}

/// A word of an `Exec`, quoted as the desktop entry spec says: in double
/// quotes if it has anything the launcher would read otherwise, with `"`,
/// `` ` ``, `$` and `\` escaped; and `%` doubled (a single one would be a
/// field code).
fn exec_quote(word: &str) -> String {
    let reserved = |c: char| c.is_whitespace() || "\"'\\><~|&;$*?#()`".contains(c);
    let word = if word.is_empty() || word.contains(reserved) {
        let mut quoted = String::from("\"");
        for c in word.chars() {
            if "\"`$\\".contains(c) {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted + "\""
    } else {
        word.to_string()
    };
    word.replace('%', "%%")
}

/// The values of an entry's `Exec` and `TryExec` lines (of every group:
/// actions have them too), as they're written.
fn exec_values(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| {
        let (key, value) = line.split_once('=')?;
        matches!(key.trim(), "Exec" | "TryExec").then_some(value)
    })
}

/// An app's own entry with the paths into `folder` on its `Exec` and
/// `TryExec` lines changed by `change` (`None`: left as it is), and marked
/// as changed by Entwine (see `CHANGED`). Everything else stays as the app
/// wrote it. `None` if nothing changed.
///
/// A path that's quoted (`"…"`) ends at the closing quote; one that isn't,
/// at a space. One with a backslash in it (written escaped, so it may not
/// be what it seems), or a new one with a character the quoting would
/// need escaped, is left alone.
fn edit_exec_paths(text: &str, folder: &Path, change: impl Fn(&str) -> Option<String>) -> Option<String> {
    let prefix = format!("{}/", folder.display());
    let mut lines: Vec<String> = Vec::new();
    let mut original_exec = None;
    let mut group = String::new();
    let mut changed = false;
    for line in text.lines() {
        if line.starts_with('[') {
            group = line.trim().to_string();
        }
        let Some((key, value)) = line.split_once('=').filter(|(key, _)| matches!(key.trim(), "Exec" | "TryExec")) else {
            lines.push(line.to_string());
            continue;
        };
        let mut new = String::new();
        let mut rest = value;
        while let Some(at) = rest.find(&prefix) {
            let quoted = rest[..at].ends_with('"');
            let end = match quoted {
                true => rest[at..].find('"').map_or(rest.len(), |i| at + i),
                false => rest[at..].find(char::is_whitespace).map_or(rest.len(), |i| at + i),
            };
            let path = &rest[at..end];
            let replacement = change(path).filter(|new| !path.contains('\\') && !new.contains(['"', '`', '$', '\\', '%', '\n']));
            new.push_str(&rest[..at]);
            match replacement {
                Some(replacement) if quoted || !replacement.contains(char::is_whitespace) => new.push_str(&replacement),
                Some(replacement) => new.push_str(&format!("\"{replacement}\"")),
                None => new.push_str(path),
            }
            rest = &rest[end..];
        }
        new.push_str(rest);
        if new != value {
            changed = true;
            if group == format!("[{GROUP}]") && key.trim() == "Exec" {
                original_exec = Some(value.to_string());
            }
        }
        lines.push(format!("{key}={new}"));
    }
    if !changed {
        return None;
    }
    // What it was before Entwine first changed it (a second change keeps that).
    if let Some(original) = original_exec.filter(|_| !text.lines().any(|line| line.starts_with(&format!("{CHANGED}=")))) {
        let header = lines.iter().position(|line| line.trim() == format!("[{GROUP}]"));
        let at = header.map_or(lines.len(), |header| {
            let next = lines.iter().skip(header + 1).position(|line| line.starts_with('[')).map_or(lines.len(), |i| header + 1 + i);
            // Before any blank lines at the end of the group.
            let mut at = next;
            while at > header + 1 && lines[at - 1].trim().is_empty() {
                at -= 1;
            }
            at
        });
        lines.insert(at, format!("{CHANGED}={original}"));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a launcher runs for an `Exec`: its field code taken out, `%%`
    /// made `%`, and the rest read as GLib reads it (as a shell would).
    fn argv(exec: &str) -> Vec<String> {
        let exec = exec.split(' ').filter(|word| !is_field_code(word)).collect::<Vec<_>>().join(" ").replace("%%", "%");
        glib::shell_parse_argv(exec.as_str()).unwrap().iter().map(|arg| arg.to_string_lossy().into_owned()).collect()
    }

    fn app(options: &str, terminal: bool) -> App {
        let mut app: App = serde_json::from_value(serde_json::json!({ "name": "My App", "type": "program" })).unwrap();
        app.launch_options = options.into();
        app.open_in_terminal = terminal;
        app
    }

    fn folders() -> crate::launch::Folders {
        crate::launch::Folders { data: "/home/sam/Entwine/My App/data $1 100%".into(), version: "/home/sam/Entwine/My App/versions/1.0/core".into(), appdir: None }
    }

    #[test]
    fn a_programs_own_entry_is_the_one_beside_it_that_runs_it() {
        let folder = std::env::temp_dir().join(format!("entwine-beside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join("blender");
        std::fs::write(&program, "").unwrap();
        assert_eq!(beside(&program), None, "none beside it");

        let entry = |exec: &str| format!("[Desktop Entry]\nType=Application\nName=Blender\nExec={exec}\nStartupWMClass=Blender\n");
        std::fs::write(folder.join("a-thumbnailer.desktop"), entry("blender-thumbnailer %u")).unwrap();
        std::fs::write(folder.join("b-link.desktop"), "[Desktop Entry]\nType=Link\nURL=https://example.com\n").unwrap();
        std::fs::write(folder.join("blender.desktop"), entry("blender %f")).unwrap();
        assert_eq!(beside(&program).as_deref(), Some(entry("blender %f").as_str()), "the one that runs it");

        std::fs::remove_file(folder.join("blender.desktop")).unwrap();
        assert_eq!(beside(&program).as_deref(), Some(entry("blender-thumbnailer %u").as_str()), "else the only application's");
        std::fs::write(folder.join("uninstall.desktop"), entry("uninstall")).unwrap();
        assert_eq!(beside(&program), None, "of several, none that runs it: none");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn exec_starts_it_as_entwine_does() {
        let program = Path::new("/home/sam/Entwine/My App/versions/1.0 (beta)/core/app$1 100%");
        let plain = exec(&app("", false), program, &[], Some("%F"), &folders());
        assert!(plain.ends_with(" %F"), "files go last: {plain}");
        assert_eq!(argv(&plain), [program.display().to_string()]);

        let with_options = exec(&app("MANGOHUD=1 %command% --fast", false), program, &["--new".into()], Some("%U"), &folders());
        let words = argv(&with_options);
        assert_eq!(words[..2], ["/bin/sh", "-c"]);
        assert_eq!(words[3], "sh", "$0, so the files are \"$@\"");
        // Run as the launcher would, with a file to open.
        let out = std::process::Command::new("/bin/sh").args(["-c", &words[2].replace(&glib::shell_quote(program.as_os_str()).to_string_lossy().to_string(), "printf '%s|'"), "sh", "a b.png"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "--new|a b.png|--fast|", "{}", words[2]);

        // An unpacked AppImage is told its folder, as it is when launched.
        let appdir = crate::launch::Folders { appdir: Some("/home/sam/Entwine/My App/versions/1.0/core".into()), ..folders() };
        assert_eq!(
            argv(&exec(&app("", false), program, &[], Some("%U"), &appdir)),
            ["/usr/bin/env".to_string(), "APPDIR=/home/sam/Entwine/My App/versions/1.0/core".into(), program.display().to_string()]
        );

        let terminal = argv(&exec(&app("", true), program, &[], None, &folders()));
        assert!(terminal[2].contains("Press Enter to close") && terminal[2].contains("\"$@\""), "{terminal:?}");

        // The app's folders, as launch options name them.
        let words = argv(&exec(&app("%command% \"$ENTWINE_DATA_FOLDER\"", false), Path::new("/bin/echo"), &[], None, &folders()));
        let out = std::process::Command::new(&words[0]).args(&words[1..]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "/home/sam/Entwine/My App/data $1 100%\n", "{words:?}");
    }

    #[test]
    fn only_the_paths_into_the_app_folder_change() {
        let folder = Path::new("/home/sam/Entwine/PhotoCraft");
        let entry = "\
[Desktop Entry]
# Written by PhotoCraft
Name=PhotoCraft
Exec=\"/home/sam/Entwine/PhotoCraft/versions/0.23.1/core/photocraft.AppImage\" %F
TryExec=/home/sam/Entwine/PhotoCraft/versions/0.23.1/core/photocraft.AppImage
Icon=ai.storyteller.photocraft

[Desktop Action new]
Exec=/home/sam/Entwine/PhotoCraft/versions/0.23.1/core/photocraft.AppImage --new-instance
";
        let active = "/home/sam/Entwine/PhotoCraft/versions/0.24.0/core/photocraft.AppImage";
        let to_active = |path: &str| (path != active).then(|| active.to_string());
        let edited = edit_exec_paths(entry, folder, to_active).unwrap();
        assert_eq!(
            edited,
            "\
[Desktop Entry]
# Written by PhotoCraft
Name=PhotoCraft
Exec=\"/home/sam/Entwine/PhotoCraft/versions/0.24.0/core/photocraft.AppImage\" %F
TryExec=/home/sam/Entwine/PhotoCraft/versions/0.24.0/core/photocraft.AppImage
Icon=ai.storyteller.photocraft
X-Entwine-Changed-Exec=\"/home/sam/Entwine/PhotoCraft/versions/0.23.1/core/photocraft.AppImage\" %F

[Desktop Action new]
Exec=/home/sam/Entwine/PhotoCraft/versions/0.24.0/core/photocraft.AppImage --new-instance
"
        );
        assert_eq!(edit_exec_paths(&edited, folder, to_active), None, "already right: untouched");

        // Moved somewhere with a space: an unquoted path gets quotes; the
        // first `Exec` before Entwine changed it stays recorded.
        let moved = edit_exec_paths(&edited, folder, |path| Some(path.replace("/home/sam/Entwine", "/media/USB Drive/Apps"))).unwrap();
        assert!(moved.contains("TryExec=\"/media/USB Drive/Apps/PhotoCraft/versions/0.24.0/core/photocraft.AppImage\"\n"), "{moved}");
        assert_eq!(moved.matches("X-Entwine-Changed-Exec=").count(), 1);
        assert!(moved.contains("X-Entwine-Changed-Exec=\"/home/sam/Entwine/PhotoCraft/versions/0.23.1/"));

        // Paths elsewhere are never touched.
        assert_eq!(edit_exec_paths("[Desktop Entry]\nExec=/opt/other/app\n", folder, |_| Some("/x".into())), None);
    }

    #[test]
    fn launchers_get_a_square_icon() {
        let folder = std::env::temp_dir().join(format!("entwine-launcher-icon-{}-{:?}", std::process::id(), std::thread::current().id()).replace(['(', ')'], ""));
        // The icon is a version's: the app's own `assets` folder isn't there yet.
        std::fs::create_dir_all(folder.join("versions/1.0").join(ASSETS)).unwrap();
        let wide = folder.join("versions/1.0").join(ASSETS).join("icon.svg");
        std::fs::write(&wide, r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 752 200"><rect width="752" height="200" fill="red"/></svg>"#).unwrap();
        let square = launcher_icon(&folder, wide.clone());
        assert_eq!(square.parent(), Some(folder.join(ASSETS).as_path()));
        assert!(square.file_name().unwrap().to_string_lossy().starts_with("launcher-icon-") && square.extension().unwrap() == "png", "{square:?}");
        let size = crate::state::ICON_PIXELS as i32;
        let image = gdk_pixbuf::Pixbuf::from_file(&square).unwrap();
        assert_eq!((image.width(), image.height()), (size, size));
        // Centered: clear above and below, the logo across the middle.
        let pixel = |x: i32, y: i32| image.read_pixel_bytes()[(y * image.rowstride() + x * 4) as usize..][..4].to_vec();
        assert_eq!(pixel(size / 2, 2)[3], 0, "transparent above");
        assert_eq!(pixel(size / 2, size / 2), [255, 0, 0, 255]);

        // A square one is copied as it is, under a new name (and the old
        // copy goes): the same icon, the same name.
        let plain = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10"/></svg>"#;
        std::fs::write(&wide, plain).unwrap();
        let copy = launcher_icon(&folder, wide.clone());
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), plain);
        assert_eq!(copy.extension().unwrap(), "svg");
        assert!(!square.exists());
        assert_eq!(launcher_icon(&folder, wide.clone()), copy);

        // Changed: a new name, so the desktop loads it again.
        std::fs::write(&wide, plain.replace("10\"/>", "10\" fill=\"blue\"/>")).unwrap();
        let changed = launcher_icon(&folder, wide.clone());
        assert_ne!(changed, copy);
        assert!(changed.exists() && !copy.exists());
        remove_launcher_icons(&folder, None);
        assert!(!changed.exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn entry_names() {
        let mut app = app("", false);
        assert_eq!(file_name_for(&app), "entwine-My-App.desktop");
        app.app_id = Some("ai.storyteller.photocraft".into());
        assert_eq!(file_name_for(&app), "ai.storyteller.photocraft.desktop", "the dock matches windows to it");
        app.app_id = Some("not/a file".into());
        assert_eq!(file_name_for(&app), "entwine-My-App.desktop");
    }
}
