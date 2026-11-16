//! [`State`]: everything Entwine keeps (its settings, and its library of
//! executables), saved in one file, `~/.local/share/entwine/entwine.json`.
//!
//! It's in the data folder (XDG_DATA_HOME), not the config folder, because
//! it's mostly the library, which the app keeps up to date itself. (And a
//! `~/.config` synced to another computer would bring a library along
//! without its files.)
//!
//! `serde` generates the JSON conversion from the struct definitions below:
//! field names are turned into camelCase (`install_location` ->
//! `installLocation`), and fields missing from an older file fall back to
//! their defaults instead of failing.
//!
//! The rules for changing the library are in `rules`.

mod rules;
#[cfg(test)]
mod tests;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::{fs, io};

use gtk::glib;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use rules::{ASSETS, CORE, DATA, Details, Outcome, Plan, Target, VERSIONS, check_folder_name, is_plain, time_since, timestamp_now, unavailable};

/// Bump this when the format changes in a way that needs migrating old files.
const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    pub schema_version: u32,
    /// The settings each executable can override with its own value.
    pub overridable: Overridable,
    /// Whether dropping a file copies it into `installLocation` or moves it there.
    pub drop_action: DropAction,
    /// Make installed files executable (downloads usually aren't). Only the
    /// starting value of each new executable's own `executable` flag.
    pub make_executable: bool,
    /// How the Library shows its apps.
    pub library_layout: LibraryLayout,
    /// Icon size in the Library's grid (and on an app's page), in pixels.
    /// Changed by zooming.
    pub grid_icon_size: u32,
    /// Keep a link to Entwine in `~/.local/bin`, so `entwine` can be typed
    /// in a terminal (see `on_path`).
    pub add_to_path: bool,
    pub executables: Vec<Executable>,
}

/// The global settings an executable can override: the defaults behind
/// each executable's [`Overrides`], which has the same fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Overridable {
    /// Where apps' folders are kept, unless an app has its own location:
    /// `<installLocation>/<displayName>/versions/<versionName>/core/<file>`.
    #[serde(with = "home_relative")]
    pub install_location: PathBuf,
    /// How often to check for and install new versions on their own.
    pub update_strategy: UpdateStrategy,
    /// How many versions to keep in total, counting the active one.
    pub version_limit: VersionLimit,
}

impl Default for Overridable {
    fn default() -> Self {
        Overridable {
            install_location: glib::home_dir().join(crate::DISPLAY_NAME),
            update_strategy: UpdateStrategy::default(),
            version_limit: VersionLimit::Keep(3),
        }
    }
}

/// For paths the user chooses: one in the home folder is saved as `~/...`,
/// and read back against whatever the home folder is then, so the files
/// still work for another user name or on another computer. Paths
/// elsewhere (another drive, say) are saved as they are. In memory, paths
/// are always full ones.
mod home_relative {
    use std::path::{Path, PathBuf};

    use gtk::glib;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        // `strip_prefix` compares whole folder names, so `/home/sam2` isn't
        // taken to be in `/home/sam`.
        match path.strip_prefix(glib::home_dir()) {
            // (Joining nothing would add a trailing `/`.)
            Ok(rest) if rest.as_os_str().is_empty() => "~".serialize(serializer),
            Ok(rest) => Path::new("~").join(rest).serialize(serializer),
            Err(_) => path.serialize(serializer),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
        Ok(expand(PathBuf::deserialize(deserializer)?))
    }

    /// `~/Apps` -> `/home/<user>/Apps`. (Not `~other/...`: that's another user's.)
    pub fn expand(path: PathBuf) -> PathBuf {
        match path.strip_prefix("~") {
            Ok(rest) => glib::home_dir().join(rest),
            Err(_) => path,
        }
    }

    /// The same, for a path that may not be set (`null` in JSON).
    pub mod option {
        use std::path::PathBuf;

        use serde::{Deserialize, Deserializer, Serializer};

        pub fn serialize<S: Serializer>(path: &Option<PathBuf>, serializer: S) -> Result<S::Ok, S::Error> {
            match path {
                Some(path) => super::serialize(path, serializer),
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<PathBuf>, D::Error> {
            Ok(Option::<PathBuf>::deserialize(deserializer)?.map(super::expand))
        }
    }
}

/// One executable's own values for the [`Overridable`] settings. `None`
/// (`null` in JSON) means "use the global one".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Overrides {
    /// The folder its folder is kept in, instead of the library folder (on
    /// another drive, say). Only changed by moving it there (see `moving`).
    #[serde(with = "home_relative::option")]
    pub install_location: Option<PathBuf>,
    pub update_strategy: Option<UpdateStrategy>,
    pub version_limit: Option<VersionLimit>,
}

/// How many versions of an executable to keep. In JSON it's a number, or
/// the word `"unlimited"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "VersionLimitJson", into = "VersionLimitJson")]
pub enum VersionLimit {
    Keep(u32),
    Unlimited,
}

impl VersionLimit {
    /// The most versions to keep, or `None` for no limit.
    pub fn limit(self) -> Option<usize> {
        match self {
            VersionLimit::Keep(n) => Some(n.max(1) as usize),
            VersionLimit::Unlimited => None,
        }
    }

    /// As the Version limit drop-down names it: "3", or "None".
    pub fn label(self) -> String {
        match self {
            VersionLimit::Keep(n) => n.to_string(),
            VersionLimit::Unlimited => "None".into(),
        }
    }
}

// What `VersionLimit` looks like in JSON. `untagged` means serde tries each
// variant's shape in turn: a number, then the string "unlimited".
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(untagged)]
enum VersionLimitJson {
    Keep(u32),
    Word(VersionLimitWord),
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum VersionLimitWord {
    Unlimited,
}

impl From<VersionLimitJson> for VersionLimit {
    fn from(json: VersionLimitJson) -> Self {
        match json {
            VersionLimitJson::Keep(n) => VersionLimit::Keep(n),
            VersionLimitJson::Word(VersionLimitWord::Unlimited) => VersionLimit::Unlimited,
        }
    }
}

impl From<VersionLimit> for VersionLimitJson {
    fn from(version_limit: VersionLimit) -> Self {
        match version_limit {
            VersionLimit::Keep(n) => VersionLimitJson::Keep(n),
            VersionLimit::Unlimited => VersionLimitJson::Word(VersionLimitWord::Unlimited),
        }
    }
}

impl Default for State {
    fn default() -> Self {
        State {
            schema_version: SCHEMA_VERSION,
            overridable: Overridable::default(),
            drop_action: DropAction::default(),
            make_executable: true,
            library_layout: LibraryLayout::default(),
            grid_icon_size: DEFAULT_GRID_ICON_SIZE,
            add_to_path: false,
            executables: Vec::new(),
        }
    }
}

/// The grid icon sizes zooming steps through, in pixels. `gridIconSize` in
/// the file can be any size; zooming goes to the next step from it.
pub const GRID_ICON_SIZES: [u32; 7] = [32, 48, 64, 96, 128, 192, 256];
/// The size zoom calls 100%, and goes back to with Ctrl+0.
pub const DEFAULT_GRID_ICON_SIZE: u32 = 64;
/// The biggest size zoom goes to.
pub const MAX_GRID_ICON_SIZE: u32 = GRID_ICON_SIZES[GRID_ICON_SIZES.len() - 1];

/// The most pixels (either way) an icon image is kept at: twice the biggest
/// zoom step, so icons are sharp at every zoom even on a 2× (HiDPI) screen.
/// Worked out from the zoom steps, so changing them changes this too: new
/// icons are then saved big enough to stay sharp. (Ones saved before keep
/// the size they were saved at.)
///
/// Why a limit at all: an icon can be any size (one chosen for an app was
/// 3223 × 2223, 4.8 MB), and decoding that took 70 ms, every time the
/// library was drawn, so zooming lagged by half a second. Icons are shrunk
/// to this when saved (`files::save_icon`), and when loaded (for ones put in
/// the library folder by hand), then kept decoded (`library::load_icon`).
pub const ICON_PIXELS: u32 = 2 * MAX_GRID_ICON_SIZE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LibraryLayout {
    /// One row per app, with its version and type.
    #[default]
    List,
    /// A grid of icons, each with the app's name below it.
    Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DropAction {
    #[default]
    Copy,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateStrategy {
    /// Update automatically, every hour or every day.
    Hourly,
    #[default]
    Daily,
    /// Never update automatically; only when asked to on the app's page.
    Off,
}

impl UpdateStrategy {
    pub const ALL: [UpdateStrategy; 3] = [UpdateStrategy::Hourly, UpdateStrategy::Daily, UpdateStrategy::Off];

    pub fn label(self) -> &'static str {
        match self {
            UpdateStrategy::Hourly => "Every hour",
            UpdateStrategy::Daily => "Every day",
            UpdateStrategy::Off => "Off",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExecutableType {
    AppImage,
    Elf,
    Script,
}

impl ExecutableType {
    /// As the Library names it: "AppImage", "Program" or "Script".
    pub fn label(self) -> &'static str {
        match self {
            ExecutableType::AppImage => "AppImage",
            ExecutableType::Elf => "Program",
            ExecutableType::Script => "Script",
        }
    }

    /// For the middle of a sentence: "an AppImage", "a program", "a script".
    pub fn in_sentence(self) -> &'static str {
        match self {
            ExecutableType::AppImage => "an AppImage",
            ExecutableType::Elf => "a program",
            ExecutableType::Script => "a script",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Executable {
    /// Also the executable's folder name, so it never contains `/`.
    pub display_name: String,
    // `type` is a reserved word in Rust, so the field is `kind` in code and `type` in JSON.
    #[serde(rename = "type")]
    pub kind: ExecutableType,
    /// AppStream or .desktop id (e.g. `ai.storyteller.photocraft`). The most
    /// reliable way to recognise a new version of an app already in the library.
    #[serde(default)]
    pub app_id: Option<String>,
    /// The version to run, whatever newer ones are installed. `None`: run
    /// the newest (see [`Executable::active`]).
    #[serde(default)]
    pub pinned_version: Option<String>,
    /// Whether this executable's files may run as programs. New apps start
    /// with the global `makeExecutable`; changing it updates the files.
    #[serde(default = "yes")]
    pub executable: bool,
    /// Oldest first.
    #[serde(default)]
    pub versions: Vec<Version>,
    /// Where new versions come from, e.g. `https://github.com/owner/repo`.
    #[serde(default)]
    pub source_url: Option<String>,
    /// Which release file to download, e.g. `photocraft-*-linux-x86_64.AppImage`.
    #[serde(default)]
    pub asset_pattern: Option<String>,
    #[serde(default)]
    pub homepage_url: Option<String>,
    /// Fallback icon when the executable doesn't carry its own.
    #[serde(default)]
    pub icon_url: Option<String>,
    /// The folder it's started in, where it finds (and makes) files given
    /// without a full path.
    #[serde(default)]
    pub run_in: RunIn,
    /// How it's started, as in Steam: arguments for the program, or a whole
    /// command with `%command%` where the program goes (see `launch`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub launch_options: String,
    #[serde(default)]
    pub last_updated: Option<String>,
    /// When its latest release was last looked up (see `ops::check_update`),
    /// so a scheduled update knows when it's next due (see `ops::due`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked: Option<String>,

    /// This executable's own values for the global `overridable` settings.
    #[serde(default)]
    pub overridable: Overrides,
}

/// Which folder an app is started in. Programs look there for (and put
/// there) files they're given without a full path: Qdrant, for one, keeps
/// its database in `./storage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunIn {
    /// The home folder, as the desktop starts apps.
    #[default]
    Home,
    /// The app's `data` folder, shared by all its versions.
    Data,
    /// The folder of the running version's own files (its `core` folder).
    Version,
}

impl RunIn {
    pub const ALL: [RunIn; 3] = [RunIn::Home, RunIn::Data, RunIn::Version];

    pub fn label(self) -> &'static str {
        match self {
            RunIn::Home => "Home folder",
            RunIn::Data => "App's data folder",
            RunIn::Version => "Version's folder",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    /// Also the version's folder name.
    pub version_name: String,
    /// The program, within the version's `core` folder: usually just a file name,
    /// but a path (`bin/app`) for an app added as a folder.
    pub file_name: String,
    pub size: u64,
    pub added: String,
    /// SHA-256 of its file, as lowercase hex. Worked out when first needed
    /// (on downloading it, or on checking for updates), to tell whether a
    /// release's file is this one without downloading it.
    #[serde(default)]
    pub sha256: Option<String>,
    /// The GitHub release file it was downloaded from, if it was. Tells the
    /// same thing for releases GitHub has no SHA-256 for.
    #[serde(default)]
    pub asset_id: Option<u64>,
    /// Its file wasn't in the library folder when it was last checked (see
    /// `sync`). Not saved: it's worked out afresh each time, so a library on
    /// a drive that isn't plugged in yet loses nothing.
    #[serde(skip)]
    pub missing: bool,
}

/// `~/.local/share/entwine/entwine.json`.
pub fn file_path() -> PathBuf {
    // Tests save too (see `ops`), but never over the real library, nor
    // over each other's (they run at the same time, each on its own thread).
    if cfg!(test) {
        let thread = format!("{:?}", std::thread::current().id()).replace(|c: char| !c.is_ascii_alphanumeric(), "");
        return std::env::temp_dir().join(format!("entwine-test-{}-{thread}", std::process::id())).join("entwine.json");
    }
    glib::user_data_dir().join(crate::APP_NAME).join(format!("{}.json", crate::APP_NAME))
}

impl State {
    /// Load from disk. A missing file gives defaults; an unreadable one is
    /// moved aside (never silently overwritten) and also gives defaults.
    pub fn load() -> Self {
        read(&file_path())
    }

    /// Write to a temporary file renamed into place, so a crash mid-write
    /// can't leave a half-written file.
    pub fn save(&self) -> io::Result<()> {
        write(&file_path(), self)
    }
}

/// Read a JSON file, or the defaults if it's missing or can't be read. One
/// that isn't valid is moved aside to `*.json.broken`, so it isn't lost
/// when the defaults are saved over it.
fn read<T: DeserializeOwned + Default>(path: &Path) -> T {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return T::default(),
        Err(e) => {
            eprintln!("Can't read {}: {e}", path.display());
            return T::default();
        }
    };
    serde_json::from_str(&text).unwrap_or_else(|e| {
        let backup = path.with_extension("json.broken");
        eprintln!("{} is not valid ({e}); moving it to {}", path.display(), backup.display());
        let _ = fs::rename(path, &backup);
        T::default()
    })
}

/// Write JSON to a temporary file and rename it into place.
fn write(path: &Path, value: &impl Serialize) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut file = fs::File::create(&tmp)?;
    file.write_all((serde_json::to_string_pretty(value)? + "\n").as_bytes())?;
    // Make sure it's really on the disk before it replaces the old file,
    // so even a power cut leaves either the old or the new one.
    file.sync_all()?;
    fs::rename(&tmp, path)
}

/// For `#[serde(default = "yes")]`: fields that default to `true`.
fn yes() -> bool {
    true
}
