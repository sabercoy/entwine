//! Icons by name, from the icon theme in use (Papirus, say): for an app
//! with no icon of its own, whose files name one (Blender's `.desktop` file
//! says `Icon=blender`). A desktop entry that gives the name, not a file,
//! gets the theme's icon, as installed apps do.
//!
//! Looked up the way the icon theme spec says, without GTK, so the command
//! line can too: the theme's folders, the themes it inherits from, then
//! `hicolor`, in each icon folder (`~/.icons`, `~/.local/share/icons`, and
//! `icons` in each of `$XDG_DATA_DIRS`), then `/usr/share/pixmaps`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use gtk::gio::prelude::*;
use gtk::{gio, glib};

/// An icon every theme has, in tests.
#[cfg(test)]
pub const TEST_NAME: &str = "entwine-test-themed-icon";
#[cfg(not(test))]
const TEST_NAME: &str = "";

/// Extensions an icon theme's files have.
const EXTENSIONS: [&str; 3] = ["svg", "png", "xpm"];

/// An icon name as a `.desktop` file's `Icon=` gives it, if it's a name
/// rather than a file: without a `/`, and without an image extension
/// (`blender.png` is `blender`, though the spec says not to write it so).
pub fn name_of(icon: &str) -> Option<String> {
    let icon = icon.trim();
    if icon.is_empty() || icon.contains('/') || icon.starts_with('.') {
        return None;
    }
    let bare = match icon.rsplit_once('.') {
        Some((stem, ext)) if EXTENSIONS.iter().any(|known| ext.eq_ignore_ascii_case(known)) => stem,
        _ => icon,
    };
    (!bare.is_empty()).then(|| bare.to_string())
}

/// Whether the icon theme in use (or one it inherits from) has an icon
/// called `name`.
pub fn has(name: &str) -> bool {
    if name_of(name).as_deref() != Some(name) {
        return false;
    }
    // (A name every test's theme has, whatever's installed.)
    if cfg!(test) && name == TEST_NAME {
        return true;
    }
    // (Asked for every app each time the library's drawn: looked for once.)
    static FOUND: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    let found = FOUND.get_or_init(Mutex::default);
    if let Some(known) = found.lock().ok().and_then(|found| found.get(name).copied()) {
        return known;
    }
    let has = look_for(name);
    if let Ok(mut found) = found.lock() {
        found.insert(name.to_string(), has);
    }
    has
}

fn look_for(name: &str) -> bool {
    let bases = bases();
    let found_in = |folder: &Path| EXTENSIONS.iter().any(|ext| folder.join(format!("{name}.{ext}")).is_file());
    chain().iter().any(|theme| theme.folders.iter().any(|folder| found_in(folder)))
        || bases.iter().any(|base| found_in(base))
        || found_in(Path::new("/usr/share/pixmaps"))
}

/// A theme's folders that hold icons, in every icon folder it's in.
struct Theme {
    folders: Vec<PathBuf>,
}

/// The theme in use, the themes it inherits from (each once), and
/// `hicolor`: worked out once.
fn chain() -> &'static [Theme] {
    static CHAIN: OnceLock<Vec<Theme>> = OnceLock::new();
    CHAIN.get_or_init(|| {
        let bases = bases();
        let mut seen = HashSet::new();
        let mut waiting = vec![theme_name()];
        let mut chain = Vec::new();
        while let Some(name) = waiting.pop() {
            if !seen.insert(name.clone()) || chain.len() > 20 {
                continue;
            }
            let Some(index) = bases.iter().map(|base| base.join(&name).join("index.theme")).find(|index| index.is_file()) else { continue };
            let file = glib::KeyFile::new();
            if file.load_from_file(&index, glib::KeyFileFlags::NONE).is_err() {
                continue;
            }
            let list = |key: &str| -> Vec<String> {
                file.string("Icon Theme", key).map(|text| text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_default()
            };
            let mut folders = Vec::new();
            for dir in list("Directories").into_iter().chain(list("ScaledDirectories")) {
                folders.extend(bases.iter().map(|base| base.join(&name).join(&dir)).filter(|folder| folder.is_dir()));
            }
            chain.push(Theme { folders });
            // The first it inherits from is looked in first.
            waiting.extend(list("Inherits").into_iter().rev());
        }
        if !seen.contains("hicolor") {
            let hicolor = bases.iter().map(|base| base.join("hicolor")).filter(|folder| folder.is_dir()).collect::<Vec<_>>();
            // (Every size and kind of folder in it.)
            let mut folders = Vec::new();
            for theme in hicolor {
                for size in std::fs::read_dir(&theme).into_iter().flatten().filter_map(Result::ok) {
                    folders.extend(std::fs::read_dir(size.path()).into_iter().flatten().filter_map(Result::ok).map(|kind| kind.path()).filter(|p| p.is_dir()));
                }
            }
            chain.push(Theme { folders });
        }
        chain
    })
}

/// The folders icon themes are in, first first.
fn bases() -> Vec<PathBuf> {
    let mut bases = vec![glib::home_dir().join(".icons"), glib::user_data_dir().join("icons")];
    bases.extend(glib::system_data_dirs().into_iter().map(|dir| dir.join("icons")));
    bases
}

/// The icon theme's name: KDE's, on KDE; else GNOME's setting (which GTK
/// follows elsewhere too); else GTK's settings file's; else `hicolor`.
fn theme_name() -> String {
    let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| desktop.split(':').any(|d| d.eq_ignore_ascii_case("KDE")));
    let from_file = |path: PathBuf, group: &str, key: &str| {
        let file = glib::KeyFile::new();
        file.load_from_file(path, glib::KeyFileFlags::NONE).ok()?;
        file.string(group, key).ok().map(String::from).filter(|name| !name.is_empty())
    };
    let config = glib::user_config_dir();
    let kde_theme = || from_file(config.join("kdeglobals"), "Icons", "Theme").or_else(|| kde.then(|| "breeze".to_string()));
    let gnome = || {
        let schema = gio::SettingsSchemaSource::default()?.lookup("org.gnome.desktop.interface", true)?;
        let settings = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
        Some(settings.string("icon-theme").to_string()).filter(|name| !name.is_empty())
    };
    let gtk = || {
        ["gtk-4.0", "gtk-3.0"].into_iter().find_map(|gtk| from_file(config.join(gtk).join("settings.ini"), "Settings", "gtk-icon-theme-name"))
    };
    let name = if kde { kde_theme().or_else(gnome).or_else(gtk) } else { gnome().or_else(gtk) };
    name.unwrap_or_else(|| "hicolor".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_not_files() {
        assert_eq!(name_of("blender").as_deref(), Some("blender"));
        assert_eq!(name_of(" org.blender.Blender ").as_deref(), Some("org.blender.Blender"));
        assert_eq!(name_of("blender.png").as_deref(), Some("blender"));
        assert_eq!(name_of("blender.SVG").as_deref(), Some("blender"));
        assert_eq!(name_of("/opt/blender/blender.svg"), None);
        assert_eq!(name_of("icons/blender"), None);
        assert_eq!(name_of(""), None);
        assert_eq!(name_of(".png"), None);
        // Not a name a theme could have.
        assert!(!has("../blender"));
    }
}
