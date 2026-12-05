//! What's being added to the library: what was dropped (or chosen, or
//! named on the command line), all of it one app's version. One of the
//! files is the program; everything else goes beside it in the version's
//! `core` folder, so each version has its own.
//!
//! A single folder is the exception: what's in it is the version, laid out
//! as it is, with the program somewhere inside. So is an archive on its
//! own, once it's unpacked into a folder (see `ops::addition_for`).

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::files::Item;
use crate::inspect::{self, Inspection, Kind};
use crate::state::AddAction;

/// Something going into the version: a dropped file or folder, or (for a
/// single dropped folder) something in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Its name in the version's `core` folder.
    pub name: String,
    pub from: PathBuf,
    pub folder: bool,
}

#[derive(Debug)]
pub struct Addition {
    /// What was dropped or chosen, in that order.
    pub paths: Vec<PathBuf>,
    /// A single folder was dropped: what's in it is the version.
    pub folder: bool,
    /// The programs, as paths within the version's `core` folder,
    /// likeliest first.
    pub programs: Vec<String>,
    /// Everything that goes into the version, the program (or what holds
    /// it) included.
    pub entries: Vec<Entry>,
    /// How many of the dropped files are AppImages: each usually an app of
    /// its own, so several are likely a mistake.
    pub appimages: usize,
    /// The archive it was unpacked from: then `paths` is the folder it was
    /// unpacked into, which only Entwine uses.
    pub archive: Option<Unpacked>,
}

/// An archive, unpacked (see `Addition::archive`).
#[derive(Debug, Clone)]
pub struct Unpacked {
    /// The archive itself.
    pub path: PathBuf,
    /// Its SHA-256, so a release's file is known as the version it became.
    pub sha256: String,
    /// The folder to delete once it's added (or isn't): the folder it was
    /// unpacked into, or what that's in.
    pub scratch: PathBuf,
}

/// How deep, and through how much, to look for programs in a folder.
const MAX_DEPTH: usize = 4;
const MAX_LOOKED_AT: usize = 5000;

impl Addition {
    /// Look at what was dropped. `Err` says why it can't be added: there's
    /// no program in it, two things have the same name, or it can't be read.
    pub fn new(paths: &[PathBuf]) -> Result<Addition, String> {
        let can_t_read = |path: &Path, e: io::Error| format!("Couldn't read {}: {e}", path.display());
        if let [folder] = paths
            && fs::metadata(folder).map_err(|e| can_t_read(folder, e))?.is_dir()
        {
            let programs = find_programs(folder).map_err(|e| can_t_read(folder, e))?;
            if programs.is_empty() {
                return Err(format!("There's no program in {}", name_of(folder)));
            }
            let entries = folder_entries(folder).map_err(|e| can_t_read(folder, e))?;
            return Ok(Addition { paths: paths.to_vec(), folder: true, programs, entries, appimages: 0, archive: None });
        }

        let several = paths.len() > 1;
        let mut entries: Vec<Entry> = Vec::new();
        // Dropped files that are programs: AppImages first, then those that
        // are already executable, otherwise in the order they were dropped.
        let mut files: Vec<(bool, bool, String)> = Vec::new();
        let mut in_folders = Vec::new();
        let mut appimages = 0;
        for path in paths {
            let name = name_of(path);
            if name.is_empty() {
                return Err(format!("{} can't be added", path.display()));
            }
            if entries.iter().any(|entry| entry.name == name) {
                return Err(format!("Two of them are named “{name}”, and only one can go beside the program"));
            }
            let meta = fs::metadata(path).map_err(|e| can_t_read(path, e))?;
            if meta.is_dir() {
                let programs = find_programs(path).map_err(|e| can_t_read(path, e))?;
                in_folders.extend(programs.into_iter().map(|program| format!("{name}/{program}")));
            } else {
                let kind = inspect::kind_of(path).map_err(|e| can_t_read(path, e))?;
                let appimage = matches!(kind, Kind::AppImage | Kind::AppImageLegacy);
                appimages += usize::from(appimage);
                // Libraries look like programs, but never are one: unless
                // it's all there is (dropped on its own, it's the user's call).
                if kind.is_program() && !(several && is_library(&name)) {
                    files.push((appimage, meta.permissions().mode() & 0o111 != 0, name.clone()));
                }
            }
            entries.push(Entry { name, from: path.clone(), folder: meta.is_dir() });
        }
        // (Stable: the same rank keeps the order dropped.)
        files.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        let programs: Vec<String> = files.into_iter().map(|(.., name)| name).chain(in_folders).collect();
        if programs.is_empty() {
            return Err(match &entries[..] {
                [] => "Nothing to add".to_string(),
                [only] => format!("{} isn't a program", only.name),
                _ => "None of them is a program, or has one in it".to_string(),
            });
        }
        Ok(Addition { paths: paths.to_vec(), folder: false, programs, entries, appimages, archive: None })
    }

    /// What's in an archive, unpacked into `folder` (named like the archive,
    /// for the name and version it suggests): as a folder dropped on its own.
    pub fn unpacked(folder: &Path, archive: Unpacked) -> Result<Addition, String> {
        match Addition::new(&[folder.to_path_buf()]) {
            Ok(addition) => Ok(Addition { archive: Some(archive), ..addition }),
            Err(problem) => {
                let _ = fs::remove_dir_all(&archive.scratch);
                // (Said of the archive, not the folder it was unpacked into.)
                Err(match problem.starts_with("There's no program") {
                    true => format!("There's no program in {}", name_of(&archive.path)),
                    false => problem,
                })
            }
        }
    }

    /// What was dropped, by its name: "tool.sh", or "tool.sh and 2 more".
    pub fn name(&self) -> String {
        if let Some(archive) = &self.archive {
            return name_of(&archive.path);
        }
        let first = self.paths.first().map(|path| name_of(path)).unwrap_or_default();
        match self.paths.len() {
            0 | 1 => first,
            n => format!("{first} and {} more", n - 1),
        }
    }

    /// Where it was dropped from: "~/Downloads/tool.sh", with "and 2 more".
    pub fn source(&self) -> String {
        if let Some(archive) = &self.archive {
            return archive.path.display().to_string();
        }
        let first = self.paths.first().map(|path| path.display().to_string()).unwrap_or_default();
        match self.paths.len() {
            0 | 1 => first,
            n => format!("{first} and {} more", n - 1),
        }
    }

    /// Inspect one of `programs`. Its `file_name` is its path within the
    /// version folder. In a folder, its name and version are guessed from
    /// the folder's name. From an archive, the release file pattern is
    /// suggested from its name: the version in it a `*`.
    pub fn program(&self, program: &str) -> io::Result<Inspection> {
        let mut info = self.inspect_program(program)?;
        // A program's own `.desktop` file says what it's called, its app ID
        // (as its window's often called: Blender's is `blender`, after
        // `blender.desktop`) and its icon. (An AppImage's packaged one
        // already has.)
        if !matches!(info.kind, inspect::Kind::AppImage | inspect::Kind::AppImageLegacy)
            && let Some((id, file)) = self.desktop_file(program)
        {
            let get = |key: &str| file.string("Desktop Entry", key).ok().map(|text| text.trim().to_string()).filter(|text| !text.is_empty());
            if let Some(name) = get("Name") {
                info.meta.name = Some(name);
            }
            info.meta.app_id = info.meta.app_id.take().or(Some(id));
            info.meta.icon_name = info.meta.icon_name.take().or_else(|| get("Icon").and_then(|icon| crate::icon_theme::name_of(&icon)));
        }
        Ok(info)
    }

    /// An application's `.desktop` file among what's added, with its name
    /// without `.desktop` (its desktop file ID): the one that runs
    /// `program`, else the one nearest the top (as Blender's
    /// `blender.desktop` is, beside its program).
    fn desktop_file(&self, program: &str) -> Option<(String, gtk::glib::KeyFile)> {
        let mut found = Vec::new();
        let mut look = |path: PathBuf, depth: usize| {
            if path.extension().is_some_and(|ext| ext == "desktop") && path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
                found.push((depth, path));
            }
        };
        for entry in &self.entries {
            if !entry.folder {
                look(entry.from.clone(), 0);
                continue;
            }
            // Its top, and the folders in it (`share/applications`'s too).
            let mut folders = vec![(entry.from.clone(), 1)];
            while let Some((folder, depth)) = folders.pop() {
                for item in std::fs::read_dir(&folder).into_iter().flatten().filter_map(Result::ok) {
                    let Ok(kind) = item.file_type() else { continue };
                    if kind.is_dir() && depth < 3 {
                        folders.push((item.path(), depth + 1));
                    } else if kind.is_file() {
                        look(item.path(), depth);
                    }
                }
            }
        }
        found.sort();
        let program_name = Path::new(program).file_name()?.to_string_lossy().into_owned();
        let files: Vec<(String, gtk::glib::KeyFile)> = found
            .into_iter()
            .filter_map(|(_, path)| {
                let file = gtk::glib::KeyFile::new();
                file.load_from_file(&path, gtk::glib::KeyFileFlags::NONE).ok()?;
                (file.string("Desktop Entry", "Type").ok()?.as_str() == "Application").then_some(())?;
                Some((path.file_stem()?.to_string_lossy().into_owned(), file))
            })
            .collect();
        let runs_it = |file: &gtk::glib::KeyFile| {
            let exec = file.string("Desktop Entry", "Exec").ok();
            let first = exec.as_deref().and_then(|exec| exec.split_whitespace().next()).map(|word| word.trim_matches('"').to_string());
            first.is_some_and(|first| Path::new(&first).file_name().is_some_and(|name| name.to_string_lossy() == program_name))
        };
        let chosen = files.iter().position(|(_, file)| runs_it(file)).unwrap_or(0);
        files.into_iter().nth(chosen)
    }

    fn inspect_program(&self, program: &str) -> io::Result<Inspection> {
        if self.folder {
            let folder = &self.paths[0];
            let mut info = inspect::inspect_as(&folder.join(program), Some(&name_of(folder)))?;
            info.file_name = program.to_string();
            if let Some(archive) = &self.archive
                && info.meta.asset_pattern.is_none()
            {
                let name = name_of(&archive.path);
                info.meta.asset_pattern =
                    info.meta.version.as_deref().filter(|version| !version.is_empty() && name.contains(version)).map(|version| name.replacen(version, "*", 1));
            }
            return Ok(info);
        }
        let (top, within) = program.split_once('/').map_or((program, None), |(top, within)| (top, Some(within)));
        let entry = self.entries.iter().find(|entry| entry.name == top);
        let entry = entry.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("there's no “{program}”")))?;
        match within {
            None => inspect::inspect(&entry.from),
            Some(within) => {
                let mut info = inspect::inspect_as(&entry.from.join(within), Some(top))?;
                info.file_name = program.to_string();
                Ok(info)
            }
        }
    }

    /// Whether `entry` is `program`, or has it in it.
    pub fn holds(&self, entry: &Entry, program: &str) -> bool {
        program == entry.name || program.strip_prefix(&entry.name).is_some_and(|rest| rest.starts_with('/'))
    }

    /// Whether other files come with the program (several things, or a
    /// folder with the program in it).
    pub fn brings_files(&self) -> bool {
        self.entries.len() > 1 || self.entries.iter().any(|entry| entry.folder)
    }

    /// Whether `program` (as a path within the version) clearly looks for
    /// the files that come with it in the folder it's started in, so a new
    /// app should run in its version's folder: its libraries are found
    /// there (see `inspect::finds_libraries_where_started`), or it's a
    /// script that uses them by a relative path without going to its own
    /// folder first. Most programs can't be told either way, and find their
    /// files by where they are: they run in the home folder, as the
    /// desktop starts apps. (One that can't find its files quits straight
    /// away, and Entwine then suggests its version's folder: see
    /// `ops::launch`.)
    pub fn needs_its_folder(&self, program: &str) -> bool {
        if !self.brings_files() {
            return false;
        }
        let Some(path) = self.path_of(program) else { return false };
        if inspect::finds_libraries_where_started(&path) {
            return true;
        }
        let others: Vec<&str> = self.entries.iter().filter(|entry| !self.holds(entry, program)).map(|entry| entry.name.as_str()).collect();
        script_uses_where_started(&path, &others)
    }

    /// Where `program` (as a path within the version) is now.
    fn path_of(&self, program: &str) -> Option<PathBuf> {
        if self.folder {
            return Some(self.paths[0].join(program));
        }
        let entry = self.entries.iter().find(|entry| self.holds(entry, program))?;
        let within = program.strip_prefix(&entry.name)?.trim_start_matches('/');
        Some(if within.is_empty() { entry.from.clone() } else { entry.from.join(within) })
    }

    /// Whether its program may be unpacked (see `Details::unpack`): it's an
    /// AppImage added on its own, not with other files or in a folder.
    pub fn can_unpack(&self) -> bool {
        !self.folder && self.archive.is_none() && self.entries.len() == 1 && self.appimages == 1
    }

    /// What adding it remembers of the archive it came from: so update
    /// checks know a release's file (the archive) as this version.
    pub fn stamp(&self, plan: &mut crate::state::Plan) {
        if let Some(archive) = &self.archive {
            plan.entry.versions[0].sha256 = Some(archive.sha256.clone());
        }
    }

    /// How its files go into the library: moved from where an archive was
    /// unpacked (`chosen` is then what's done with the archive: see
    /// `tidy_up`), else as `chosen`.
    pub fn moves_files(&self, chosen: AddAction) -> AddAction {
        match self.archive {
            Some(_) => AddAction::Move,
            None => chosen,
        }
    }

    /// What to copy or move where: everything into the version's `core`
    /// folder.
    /// Image files among what goes into the version (see
    /// `files::image_files`: not links): as paths within its `core`
    /// folder, and where each is now.
    pub fn image_files(&self) -> Vec<(String, PathBuf)> {
        let mut found = Vec::new();
        for entry in &self.entries {
            if entry.folder {
                let inner = crate::files::image_files(&entry.from);
                found.extend(inner.into_iter().map(|path| (format!("{}/{path}", entry.name), entry.from.join(&path))));
            } else if crate::files::is_image_name(Path::new(&entry.name)) && entry.from.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
                found.push((entry.name.clone(), entry.from.clone()));
            }
        }
        // Those near the top first.
        found.sort_by_key(|(path, _)| (path.matches('/').count(), path.clone()));
        found
    }

    pub fn items(&self, core_folder: &Path) -> Vec<Item> {
        self.entries.iter().map(|entry| Item { from: entry.from.clone(), to: core_folder.join(&entry.name) }).collect()
    }

    /// Once it's added, as `chosen`: the archive moved in (deleted, now
    /// that it's unpacked) or copied (kept), and what it was unpacked into
    /// deleted. A dropped folder moved in: the folder, now that everything
    /// in it went.
    pub fn tidy_up(&self, chosen: AddAction) {
        match &self.archive {
            Some(archive) => {
                self.discard();
                if chosen == AddAction::Move {
                    let _ = fs::remove_file(&archive.path);
                }
            }
            None if self.folder && chosen == AddAction::Move => {
                let _ = fs::remove_dir(&self.paths[0]);
            }
            None => {}
        }
    }

    /// When it isn't added: what an archive was unpacked into, deleted.
    pub fn discard(&self) {
        if let Some(archive) = &self.archive {
            let _ = fs::remove_dir_all(&archive.scratch);
        }
    }
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn is_library(name: &str) -> bool {
    name.ends_with(".so") || name.contains(".so.")
}

/// The programs in a folder, as paths within it, likeliest first:
/// AppImages, then those nearest the top, then those named like the folder.
/// Programs and scripts count only if they're executable, and shared
/// libraries (`.so`), though they look like programs, never do.
fn find_programs(folder: &Path) -> io::Result<Vec<String>> {
    let folder_name = folder.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut found: Vec<(bool, usize, bool, String)> = Vec::new();
    let mut pending = vec![(PathBuf::new(), 0)];
    let mut looked_at = 0;
    while let Some((relative, depth)) = pending.pop() {
        for entry in fs::read_dir(folder.join(&relative))?.filter_map(|e| e.ok()) {
            looked_at += 1;
            if looked_at > MAX_LOOKED_AT {
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = relative.join(&name);
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !name.starts_with('.') && depth + 1 < MAX_DEPTH {
                    pending.push((path, depth + 1));
                }
                continue;
            }
            if !kind.is_file() || name.starts_with('.') {
                continue;
            }
            let full = entry.path();
            let executable = entry.metadata().is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
            let appimage = match inspect::kind_of(&full) {
                Ok(Kind::AppImage | Kind::AppImageLegacy) => true,
                Ok(Kind::Elf | Kind::Script) if executable && !is_library(&name) => false,
                _ => continue,
            };
            let named_like = folder_name.contains(&name.to_lowercase()) || name.to_lowercase().contains(&folder_name);
            found.push((appimage, depth, named_like, path.to_string_lossy().into_owned()));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(b.2.cmp(&a.2)).then(a.3.cmp(&b.3)));
    Ok(found.into_iter().map(|(.., path)| path).collect())
}

/// What's in a dropped folder, by name.
fn folder_entries(folder: &Path) -> io::Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = fs::read_dir(folder)?
        .filter_map(|e| e.ok())
        .map(|entry| Entry { name: entry.file_name().to_string_lossy().into_owned(), folder: entry.path().is_dir(), from: entry.path() })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

/// Whether a script at `path` uses any of `others` (what's beside it in
/// its version) by a relative path (`./data`, `data/levels`), without first
/// going to its own folder or working out where it is (`cd "$(dirname
/// "$0")"`, `$APPDIR`, `$HERE`). Not a script, or none of that: `false`.
fn script_uses_where_started(path: &Path, others: &[&str]) -> bool {
    const MOST: u64 = 256 << 10;
    let mut text = String::new();
    let read = fs::File::open(path).and_then(|file| io::Read::read_to_string(&mut io::Read::take(file, MOST), &mut text));
    if read.is_err() || !text.starts_with("#!") {
        return false;
    }
    let finds_itself = ["dirname", "$0%/*", "${0%/*}", "BASH_SOURCE", "readlink -f", "realpath", "$APPDIR", "${APPDIR", "$HERE", "${HERE"];
    if finds_itself.iter().any(|sign| text.contains(sign)) {
        return false;
    }
    let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || "_-.$/".contains(c)));
    others.iter().any(|name| {
        [format!("./{name}"), format!("{name}/")].iter().any(|used| {
            text.match_indices(used.as_str()).any(|(at, _)| {
                let before = text[..at].chars().next_back();
                // (`./name` starts a path on its own; `name/` must, too.)
                used.starts_with("./") || boundary(before)
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, contents: &[u8], mode: u32) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    }

    const ELF: &[u8] = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0";
    const APPIMAGE: &[u8] = b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0";

    fn to(items: &[Item]) -> Vec<&Path> {
        items.iter().map(|item| item.to.as_path()).collect()
    }

    #[test]
    fn its_image_files_are_listed_top_first() {
        let root = std::env::temp_dir().join(format!("entwine-addition-images-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let app = root.join("App");
        fs::create_dir_all(app.join("share/icons/hicolor")).unwrap();
        for file in ["logo.PNG", "notes.txt", "share/icons/app.svg", "share/icons/hicolor/app.png"] {
            fs::write(app.join(file), b"").unwrap();
        }
        fs::write(app.join("app"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(app.join("app"), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("logo.PNG", app.join("link.png")).unwrap();
        let addition = Addition::new(std::slice::from_ref(&app)).unwrap();
        let found: Vec<String> = addition.image_files().into_iter().map(|(path, _)| path).collect();
        assert_eq!(found, ["logo.PNG", "share/icons/app.svg", "share/icons/hicolor/app.png"], "not links, nor other files");
        assert_eq!(addition.image_files()[1].1, app.join("share/icons/app.svg"), "where it is now");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_icon_is_named_by_a_desktop_file_among_the_files() {
        let root = std::env::temp_dir().join(format!("entwine-icon-name-{}", std::process::id()));
        let app = root.join("blender-5.0.0-linux-x64");
        write(&app, "blender", ELF, 0o755);
        write(&app, "share/applications/other.desktop", b"[Desktop Entry]\nType=Application\nExec=other\nIcon=other\n", 0o644);
        write(&app, "blender.desktop", b"[Desktop Entry]\nType=Application\nName=Blender\nExec=blender %f\nIcon=blender\n", 0o644);
        let addition = Addition::new(std::slice::from_ref(&app)).unwrap();
        let info = addition.program("blender").unwrap();
        assert_eq!(info.meta.icon_name.as_deref(), Some("blender"), "the one nearest the top");
        assert_eq!(info.meta.app_id.as_deref(), Some("blender"), "its file's name, as its window's often called");
        assert_eq!(info.meta.name.as_deref(), Some("Blender"), "its own name, not the folder's");

        // A file, not a name: the theme can't have it.
        write(&app, "blender.desktop", b"[Desktop Entry]\nType=Application\nIcon=/opt/blender/blender.svg\n", 0o644);
        fs::remove_file(app.join("share/applications/other.desktop")).unwrap();
        let addition = Addition::new(std::slice::from_ref(&app)).unwrap();
        assert_eq!(addition.program("blender").unwrap().meta.icon_name, None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_folder_is_the_version() {
        let root = std::env::temp_dir().join(format!("entwine-adding-{}", std::process::id()));
        let tool = root.join("tool-2.1.0");
        write(&tool, "bin/tool", ELF, 0o755);
        write(&tool, "bin/helper.sh", b"#!/bin/sh\n", 0o755);
        write(&tool, "lib/libtool.so.1", ELF, 0o755);
        write(&tool, "README", b"hi", 0o644);

        let addition = Addition::new(std::slice::from_ref(&tool)).unwrap();
        assert!(addition.folder);
        assert_eq!(addition.programs, ["bin/tool", "bin/helper.sh"], "named like the folder first; libraries aren't programs");
        assert_eq!(addition.name(), "tool-2.1.0");

        let info = addition.program("bin/tool").unwrap();
        assert_eq!(info.file_name, "bin/tool");
        assert_eq!(info.meta.version.as_deref(), Some("2.1.0"), "guessed from the folder's name");
        assert!(addition.holds(&addition.entries[1], "bin/tool"));
        assert!(!addition.holds(&addition.entries[1], "binary"));

        // Everything in it, laid out as it is.
        let items = addition.items(Path::new("/v"));
        assert_eq!(to(&items), [Path::new("/v/README"), Path::new("/v/bin"), Path::new("/v/lib")]);
        assert_eq!(items[1].from, tool.join("bin"));

        write(&root, "nothing/notes.txt", b"hi", 0o755);
        assert!(Addition::new(&[root.join("nothing")]).unwrap_err().contains("no program in nothing"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn whats_dropped_together_is_one_app() {
        let root = std::env::temp_dir().join(format!("entwine-adding-files-{}", std::process::id()));
        write(&root, "tool.sh", b"#!/bin/sh\n", 0o644);
        write(&root, "libtool.so", ELF, 0o755);
        write(&root, "assets/helper", ELF, 0o755);
        write(&root, "assets/font.ttf", b"", 0o644);
        write(&root, "README", b"hi", 0o644);
        let dropped = ["tool.sh", "libtool.so", "assets", "README"].map(|name| root.join(name));

        let addition = Addition::new(&dropped).unwrap();
        assert!(!addition.folder);
        assert_eq!(addition.programs, ["tool.sh", "assets/helper"], "dropped files first; libraries aren't programs");
        assert_eq!(addition.name(), "tool.sh and 3 more");
        assert_eq!(addition.program("tool.sh").unwrap().file_name, "tool.sh");
        let helper = addition.program("assets/helper").unwrap();
        assert_eq!((helper.file_name.as_str(), helper.kind), ("assets/helper", Kind::Elf));

        // All of it beside the program, whichever that is.
        let items = addition.items(Path::new("/v"));
        assert_eq!(to(&items), [Path::new("/v/tool.sh"), Path::new("/v/libtool.so"), Path::new("/v/assets"), Path::new("/v/README")]);
        assert_eq!(items[2].from, root.join("assets"));

        // Only a library, on its own: it's the user's call.
        assert_eq!(Addition::new(&[root.join("libtool.so")]).unwrap().programs, ["libtool.so"]);
        assert!(Addition::new(&[root.join("README")]).unwrap_err().contains("README isn't a program"));
        assert!(Addition::new(&[root.join("README"), root.join("libtool.so")]).unwrap_err().contains("None of them"));

        // Two with the same name can't both go beside it.
        write(&root, "other/README", b"", 0o644);
        assert!(Addition::new(&[root.join("tool.sh"), root.join("README"), root.join("other/README")]).unwrap_err().contains("named “README”"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn appimages_come_first_and_are_counted() {
        let root = std::env::temp_dir().join(format!("entwine-adding-appimages-{}", std::process::id()));
        write(&root, "run.sh", b"#!/bin/sh\n", 0o755);
        write(&root, "A.AppImage", APPIMAGE, 0o644);
        write(&root, "B.AppImage", APPIMAGE, 0o644);
        let addition = Addition::new(&["run.sh", "A.AppImage", "B.AppImage"].map(|name| root.join(name))).unwrap();
        assert_eq!(addition.programs, ["A.AppImage", "B.AppImage", "run.sh"]);
        assert_eq!(addition.appimages, 2);
        fs::remove_dir_all(&root).unwrap();
    }
}
