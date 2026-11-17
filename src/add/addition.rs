//! What's being added to the library: a program file, or a folder with a
//! program in it, and the files around it that can come along.
//!
//! Programs often keep other files beside them. Some come with the program
//! (a `lib` folder, its resources): those belong to a version, and each
//! version has its own. Others the program makes as it runs (Qdrant's
//! `storage` database): those belong to the app, in its `data` folder,
//! shared by every version and kept through updates. Which is which can't
//! be told from the outside, so the Add to Library form asks, starting
//! from the suggestions made here.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use gtk::glib;

use crate::files::Item;
use crate::inspect::{self, Inspection, Kind};

/// Where something next to (or in) what's being added goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// It stays where it is.
    Leave,
    /// Into the version's `core` folder: it comes with this version.
    Version,
    /// Into the app's data folder: the app makes or keeps it.
    Data,
}

impl Place {
    pub const ALL: [Place; 3] = [Place::Leave, Place::Version, Place::Data];

    pub fn label(self) -> &'static str {
        match self {
            Place::Leave => "Leave it",
            Place::Version => "This version",
            Place::Data => "App data",
        }
    }
}

/// Something next to a program file, or in a folder being added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extra {
    pub name: String,
    pub folder: bool,
    /// Where it goes unless the user chooses otherwise.
    pub suggested: Place,
}

#[derive(Debug)]
pub struct Addition {
    /// The file or folder dropped or chosen.
    pub path: PathBuf,
    pub folder: bool,
    /// For a folder, the programs in it, as paths within it, likeliest
    /// first; for a file, just its own name.
    pub programs: Vec<String>,
    /// What else can come along: what's in the folder, or next to the file.
    pub extras: Vec<Extra>,
}

/// Names of things a program usually makes or keeps as it runs, suggested
/// for the app's data folder.
const DATA_NAMES: &[&str] = &[
    "cache", "conf", "config", "data", "database", "db", "log", "logs", "profile", "profiles", "save", "saves",
    "settings", "snapshots", "storage", "userdata", "user_data",
];

/// Folders whose other files are no business of a program in them: the
/// home folder, Downloads and the like hold all sorts.
fn shared_folders() -> Vec<PathBuf> {
    let mut folders = vec![glib::home_dir(), PathBuf::from("/"), glib::tmp_dir()];
    let special = [
        glib::UserDirectory::Desktop,
        glib::UserDirectory::Documents,
        glib::UserDirectory::Downloads,
        glib::UserDirectory::Music,
        glib::UserDirectory::Pictures,
        glib::UserDirectory::PublicShare,
        glib::UserDirectory::Templates,
        glib::UserDirectory::Videos,
    ];
    folders.extend(special.into_iter().filter_map(glib::user_special_dir));
    folders
}

/// Past this many things beside a file, its folder is taken to hold all
/// sorts, not one program's files.
const MAX_NEIGHBOURS: usize = 50;
/// How deep, and through how much, to look for programs in a folder.
const MAX_DEPTH: usize = 4;
const MAX_LOOKED_AT: usize = 5000;

impl Addition {
    /// Look at a dropped file or folder. `Ok(None)`: there's no program in it.
    pub fn new(path: &Path) -> io::Result<Option<Addition>> {
        let folder = fs::metadata(path)?.is_dir();
        let addition = if folder {
            let programs = find_programs(path)?;
            if programs.is_empty() {
                return Ok(None);
            }
            Addition { path: path.to_path_buf(), folder, programs, extras: folder_extras(path)? }
        } else {
            if !inspect::kind_of(path)?.is_program() {
                return Ok(None);
            }
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            Addition { path: path.to_path_buf(), folder, programs: vec![name], extras: neighbours(path)? }
        };
        Ok(Some(addition))
    }

    /// The dropped file or folder's own name.
    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Inspect one of `programs`. Its `file_name` is its path within the
    /// version folder; in a folder, its name and version are guessed from
    /// the folder's name.
    pub fn program(&self, program: &str) -> io::Result<Inspection> {
        if !self.folder {
            return inspect::inspect(&self.path);
        }
        let mut info = inspect::inspect_as(&self.path.join(program), Some(&self.name()))?;
        info.file_name = program.to_string();
        Ok(info)
    }

    /// Whether `extra` has `program` in it, so must go with the version.
    pub fn holds(&self, extra: &Extra, program: &str) -> bool {
        self.folder && program.split('/').next() == Some(extra.name.as_str())
    }

    /// Where each extra goes, given the places chosen for them (in the
    /// order of `extras`); the one holding the program always goes with it.
    pub fn places(&self, program: &str, chosen: &[Place]) -> Vec<Place> {
        self.extras
            .iter()
            .zip(chosen)
            .map(|(extra, place)| if self.holds(extra, program) { Place::Version } else { *place })
            .collect()
    }

    /// What to copy or move where, to add `program` and the extras to the
    /// version's `core` folder and the app's data folder.
    pub fn items(&self, program: &str, chosen: &[Place], core_folder: &Path, data_folder: &Path) -> Vec<Item> {
        let source = self.source_folder();
        let mut items = Vec::new();
        if !self.folder {
            items.push(Item { from: self.path.clone(), to: core_folder.join(program) });
        }
        for (extra, place) in self.extras.iter().zip(self.places(program, chosen)) {
            let to = match place {
                Place::Leave => continue,
                Place::Version => core_folder.join(&extra.name),
                Place::Data => data_folder.join(&extra.name),
            };
            items.push(Item { from: source.join(&extra.name), to });
        }
        items
    }

    /// The extras that would land on something already in the data folder.
    pub fn clashes(&self, program: &str, chosen: &[Place], data_folder: &Path) -> Vec<String> {
        self.extras
            .iter()
            .zip(self.places(program, chosen))
            .filter(|(extra, place)| *place == Place::Data && data_folder.join(&extra.name).symlink_metadata().is_ok())
            .map(|(extra, _)| extra.name.clone())
            .collect()
    }

    /// After moving: the dropped folder, if everything in it went.
    pub fn tidy_up(&self) {
        if self.folder {
            let _ = fs::remove_dir(&self.path);
        }
    }

    /// The folder the extras are in.
    fn source_folder(&self) -> PathBuf {
        if self.folder {
            self.path.clone()
        } else {
            self.path.parent().map(Path::to_path_buf).unwrap_or_default()
        }
    }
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
            let library = name.ends_with(".so") || name.contains(".so.");
            let appimage = match inspect::kind_of(&full) {
                Ok(Kind::AppImage | Kind::AppImageLegacy) => true,
                Ok(Kind::Elf | Kind::Script) if executable && !library => false,
                _ => continue,
            };
            let named_like = folder_name.contains(&name.to_lowercase()) || name.to_lowercase().contains(&folder_name);
            found.push((appimage, depth, named_like, path.to_string_lossy().into_owned()));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(b.2.cmp(&a.2)).then(a.3.cmp(&b.3)));
    Ok(found.into_iter().map(|(.., path)| path).collect())
}

/// What's in a folder being added. Each is suggested to go with the
/// version, except what the program likely made (see `DATA_NAMES`, and
/// hidden files, which are mostly settings or state).
fn folder_extras(folder: &Path) -> io::Result<Vec<Extra>> {
    let mut extras: Vec<Extra> = fs::read_dir(folder)?
        .filter_map(|e| e.ok())
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let data = name.starts_with('.') || DATA_NAMES.contains(&name.to_lowercase().as_str());
            Extra { folder: entry.path().is_dir(), suggested: if data { Place::Data } else { Place::Version }, name }
        })
        .collect();
    extras.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(extras)
}

/// What's next to a program file, all left where they are unless chosen.
/// None for a file in a folder that holds all sorts (see `shared_folders`).
fn neighbours(file: &Path) -> io::Result<Vec<Extra>> {
    let Some(parent) = file.parent() else { return Ok(Vec::new()) };
    if shared_folders().iter().any(|shared| shared == parent) {
        return Ok(Vec::new());
    }
    let mut extras: Vec<Extra> = fs::read_dir(parent)?
        .filter_map(|e| e.ok())
        .filter(|entry| entry.path() != file)
        .map(|entry| Extra { name: entry.file_name().to_string_lossy().into_owned(), folder: entry.path().is_dir(), suggested: Place::Leave })
        .collect();
    if extras.len() > MAX_NEIGHBOURS {
        return Ok(Vec::new());
    }
    extras.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(extras)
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

    #[test]
    fn a_folder_with_a_program_and_its_data() {
        let root = std::env::temp_dir().join(format!("entwine-adding-{}", std::process::id()));
        let tool = root.join("tool-2.1.0");
        write(&tool, "bin/tool", ELF, 0o755);
        write(&tool, "bin/helper.sh", b"#!/bin/sh\n", 0o755);
        write(&tool, "lib/libtool.so.1", ELF, 0o755);
        write(&tool, "README", b"hi", 0o644);
        write(&tool, "storage/db", b"", 0o644);
        write(&tool, ".initialized", b"", 0o644);

        let addition = Addition::new(&tool).unwrap().unwrap();
        assert_eq!(addition.programs, ["bin/tool", "bin/helper.sh"], "named like the folder first; libraries aren't programs");
        let suggested: Vec<(&str, Place)> = addition.extras.iter().map(|e| (e.name.as_str(), e.suggested)).collect();
        assert_eq!(
            suggested,
            [(".initialized", Place::Data), ("README", Place::Version), ("bin", Place::Version), ("lib", Place::Version), ("storage", Place::Data)]
        );

        let info = addition.program("bin/tool").unwrap();
        assert_eq!(info.file_name, "bin/tool");
        assert_eq!(info.meta.version.as_deref(), Some("2.1.0"), "guessed from the folder's name");

        // `bin` goes with the version, whatever's chosen for it.
        let chosen = [Place::Data, Place::Leave, Place::Leave, Place::Version, Place::Data];
        let items = addition.items("bin/tool", &chosen, Path::new("/v"), Path::new("/d"));
        let to: Vec<&Path> = items.iter().map(|i| i.to.as_path()).collect();
        assert_eq!(to, [Path::new("/d/.initialized"), Path::new("/v/bin"), Path::new("/v/lib"), Path::new("/d/storage")]);
        assert_eq!(items[1].from, tool.join("bin"));

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_file_and_whats_next_to_it() {
        let root = std::env::temp_dir().join(format!("entwine-adding-file-{}", std::process::id()));
        write(&root, "Qdrant/qdrant-x86_64.AppImage", APPIMAGE, 0o644);
        write(&root, "Qdrant/storage/raft_state.json", b"{}", 0o644);
        write(&root, "Qdrant/.qdrant-initialized", b"", 0o644);

        let addition = Addition::new(&root.join("Qdrant/qdrant-x86_64.AppImage")).unwrap().unwrap();
        assert_eq!(addition.programs, ["qdrant-x86_64.AppImage"]);
        let names: Vec<&str> = addition.extras.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, [".qdrant-initialized", "storage"]);
        assert!(addition.extras.iter().all(|e| e.suggested == Place::Leave), "nothing comes along unless chosen");

        let chosen = [Place::Data, Place::Data];
        let items = addition.items("qdrant-x86_64.AppImage", &chosen, Path::new("/v"), Path::new("/d"));
        let to: Vec<&Path> = items.iter().map(|i| i.to.as_path()).collect();
        assert_eq!(to, [Path::new("/v/qdrant-x86_64.AppImage"), Path::new("/d/.qdrant-initialized"), Path::new("/d/storage")]);

        // Something already in the data folder isn't replaced.
        fs::create_dir_all(root.join("data/storage")).unwrap();
        assert_eq!(addition.clashes("qdrant-x86_64.AppImage", &chosen, &root.join("data")), ["storage"]);

        // Not a program at all.
        assert!(Addition::new(&root.join("Qdrant/storage/raft_state.json")).unwrap().is_none());
        assert!(Addition::new(&root.join("Qdrant/storage")).unwrap().is_none());
        fs::remove_dir_all(&root).unwrap();
    }
}
