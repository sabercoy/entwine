//! Work out what a dropped file is and gather whatever metadata it carries,
//! without ever running it.

use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::appimage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    AppImage,
    AppImageLegacy,
    Elf,
    Script,
    Archive(&'static str),
    Folder,
    Other,
}

impl Kind {
    /// Identify a file from its first bytes ("magic numbers").
    fn detect(header: &[u8]) -> Kind {
        if header.starts_with(b"\x7fELF") {
            // AppImages are ELF programs with "AI" and a type byte at offset 8.
            match header.get(8..11) {
                Some(b"AI\x02") => Kind::AppImage,
                Some(b"AI\x01") => Kind::AppImageLegacy,
                _ => Kind::Elf,
            }
        } else if header.starts_with(b"PK\x03\x04") {
            Kind::Archive("Zip archive")
        } else if header.starts_with(&[0x1f, 0x8b]) {
            Kind::Archive("gzip archive (probably .tar.gz)")
        } else if header.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00]) {
            Kind::Archive("xz archive (probably .tar.xz)")
        } else if header.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
            Kind::Archive("zstd archive (probably .tar.zst)")
        } else if header.starts_with(b"#!") {
            Kind::Script
        } else {
            Kind::Other
        }
    }

    /// Whether it's something that runs, which the library can hold.
    pub fn is_program(self) -> bool {
        matches!(self, Kind::AppImage | Kind::AppImageLegacy | Kind::Elf | Kind::Script)
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::AppImage => "AppImage",
            Kind::AppImageLegacy => "AppImage (type 1, legacy)",
            Kind::Elf => "Program (ELF)",
            Kind::Script => "Script",
            Kind::Archive(label) => label,
            Kind::Folder => "Folder",
            Kind::Other => "Other file",
        }
    }

    /// The icon theme's full-color fallback for this kind of file: the same
    /// icon the desktop shows for an app that doesn't name its own.
    pub fn icon_name(self) -> &'static str {
        match self {
            Kind::AppImage | Kind::AppImageLegacy | Kind::Elf => "application-x-executable",
            Kind::Script => "text-x-script",
            Kind::Archive(_) => "package-x-generic",
            Kind::Folder => "folder",
            Kind::Other => "text-x-generic",
        }
    }
}

/// Everything we could find out about a program. Every field is optional
/// because every source of information is.
#[derive(Debug, Default)]
pub struct Metadata {
    pub name: Option<String>,
    pub app_id: Option<String>,
    pub version: Option<String>,
    pub summary: Option<String>,
    pub source_url: Option<String>,
    pub asset_pattern: Option<String>,
    pub homepage_url: Option<String>,
    pub icon: Option<IconData>,
    /// What its window's called, where its own `.desktop` file may be wrong
    /// (see `App::window_class`).
    pub window_class: Option<String>,
    /// Its own update information asks for pre-releases too (see
    /// `App::pre_releases`).
    pub pre_releases: bool,
    /// The icon its `.desktop` file names (`blender`), for when it has
    /// none of its own: the icon theme's, if it has one (see `icon_theme`).
    pub icon_name: Option<String>,
}

/// Raw PNG/SVG bytes. A wrapper so debug output prints the size, not every byte.
pub struct IconData(pub Vec<u8>);

impl fmt::Debug for IconData {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

#[derive(Debug)]
pub struct Inspection {
    pub path: PathBuf,
    pub file_name: String,
    pub kind: Kind,
    pub size: u64,
    /// For scripts: the program named on the `#!` line, e.g. `bash`.
    pub interpreter: Option<String>,
    /// For programs: whether it uses a library for windows or graphics
    /// (see `WINDOWED`), so it likely has a window.
    pub windowed: bool,
    /// For AppImages: it can't run here as it is, only unpacked (see
    /// `appimage::needs_missing_fuse`).
    pub needs_missing_fuse: bool,
    /// For programs (and AppImages, by their runtime): the processor it's
    /// built for, as Rust names them (`x86_64`, `aarch64`...; see
    /// `processor`), if it says one Entwine knows.
    pub processor: Option<&'static str>,
    pub meta: Metadata,
}

/// The processor a program is built for, from its ELF header (`e_machine`,
/// with its 32- or 64-bit class), named as Rust names processors
/// (`std::env::consts::ARCH`). `None`: not a program, or one for a
/// processor Entwine doesn't know.
fn processor(header: &[u8]) -> Option<&'static str> {
    if !header.starts_with(b"\x7fELF") || header.len() < 20 {
        return None;
    }
    let bits64 = header[4] == 2;
    let machine = match header[5] {
        1 => u16::from_le_bytes([header[18], header[19]]),
        2 => u16::from_be_bytes([header[18], header[19]]),
        _ => return None,
    };
    Some(match (machine, bits64) {
        (0x3e, true) => "x86_64",
        (0x03, false) => "x86",
        (0xb7, true) => "aarch64",
        (0x28, false) => "arm",
        (0xf3, true) => "riscv64",
        (0x15, true) => "powerpc64",
        (0x16, true) => "s390x",
        (0x102, true) => "loongarch64",
        _ => return None,
    })
}

/// The processor the program at `path` is built for (see `processor`).
pub fn processor_of(path: &Path) -> Option<&'static str> {
    processor(&read_header(path).ok()?)
}

/// Whether the program at `path` finds its libraries in the folder it's
/// started in: its RUNPATH (or RPATH) has a relative folder (`lib`,
/// `./lib`), rather than one by its own place (`$ORIGIN/lib`) or a full
/// path. Only its headers are read.
pub fn finds_libraries_where_started(path: &Path) -> bool {
    use object::read::elf::{Dyn, FileHeader, SectionTable};
    fn relative<E: FileHeader<Endian = object::Endianness>>(data: object::read::ReadCache<&File>) -> Option<bool> {
        let header = E::parse(&data).ok()?;
        let endian = header.endian().ok()?;
        let sections: SectionTable<E, _> = header.sections(endian, &data).ok()?;
        let (entries, link) = sections.dynamic(endian, &data).ok()??;
        let strings = sections.strings(endian, &data, link).ok()?;
        let mut paths = Vec::new();
        for entry in entries {
            let tag = entry.tag(endian);
            if tag == object::elf::DT_RUNPATH || tag == object::elf::DT_RPATH {
                paths.push(String::from_utf8_lossy(entry.string(endian, strings).ok()?).into_owned());
            }
        }
        Some(paths.iter().flat_map(|path| path.split(':')).any(|folder| {
            !folder.is_empty() && !folder.starts_with('/') && !folder.starts_with("$ORIGIN") && !folder.starts_with("${ORIGIN}")
        }))
    }
    let Ok(file) = File::open(path) else { return false };
    let data = object::read::ReadCache::new(&file);
    match object::FileKind::parse(&data) {
        Ok(object::FileKind::Elf64) => relative::<object::elf::FileHeader64<object::Endianness>>(data),
        Ok(object::FileKind::Elf32) => relative::<object::elf::FileHeader32<object::Endianness>>(data),
        _ => None,
    }
    .unwrap_or(false)
}

/// A processor (as `processor` names it), as people know it.
pub fn processor_label(processor: &str) -> String {
    match processor {
        "x86_64" => "64-bit PC (x86-64)".into(),
        "x86" => "32-bit PC (x86)".into(),
        "aarch64" => "64-bit ARM (aarch64)".into(),
        "arm" => "32-bit ARM".into(),
        "riscv64" => "RISC-V (riscv64)".into(),
        "powerpc64" => "POWER (ppc64)".into(),
        "s390x" => "IBM Z (s390x)".into(),
        "loongarch64" => "LoongArch (loongarch64)".into(),
        other => other.to_string(),
    }
}

/// Why a program for `processor` likely won't run here, if it's not this
/// computer's: said where it's added, on its page, and when it won't start.
pub fn processor_warning(processor: Option<&str>) -> Option<String> {
    let processor = processor.filter(|processor| *processor != std::env::consts::ARCH)?;
    Some(format!(
        "It's built for a {} computer, and this one is a {}: it likely won't run here",
        processor_label(processor),
        processor_label(std::env::consts::ARCH)
    ))
}

/// Libraries only a program with a window uses (the start of their file
/// names): toolkits, and what they draw with.
const WINDOWED: [&str; 14] = [
    "libgtk-",
    "libgdk-",
    "libQt5Gui",
    "libQt6Gui",
    "libSDL2",
    "libSDL3",
    "libSDL-1.2",
    "libX11",
    "libxcb.",
    "libwayland-client",
    "libGL.",
    "libEGL",
    "libvulkan",
    "libglfw",
];

pub fn inspect(path: &Path) -> io::Result<Inspection> {
    inspect_as(path, None)
}

/// What kind of file this is, from its first bytes alone: quick, for
/// looking through a folder for its programs.
pub fn kind_of(path: &Path) -> io::Result<Kind> {
    if std::fs::metadata(path)?.is_dir() {
        return Ok(Kind::Folder);
    }
    Ok(Kind::detect(&read_header(path)?))
}

/// Like `inspect`, but for a program in a folder named `folder` (as in
/// `qdrant-1.2.3/bin/qdrant`): its name and version are guessed from the
/// folder's name first, then the file's.
pub fn inspect_as(path: &Path, folder: Option<&str>) -> io::Result<Inspection> {
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stat = std::fs::metadata(path)?;
    let header = if stat.is_dir() { Vec::new() } else { read_header(path)? };
    let kind = if stat.is_dir() { Kind::Folder } else { Kind::detect(&header) };

    let mut meta = match kind {
        Kind::AppImage => appimage::read_metadata(path).unwrap_or_else(|e| {
            eprintln!("Couldn't read inside {}: {e}", path.display());
            Metadata::default()
        }),
        _ => Metadata::default(),
    };

    // Whatever the file itself didn't say, guess from its name.
    for name in folder.into_iter().chain([file_name.as_str()]) {
        let (name_guess, version_guess) = guess_from_file_name(name);
        fill(&mut meta.name, name_guess);
        fill(&mut meta.version, version_guess);
    }
    meta.version = meta.version.map(|v| normalize_version(&v));

    Ok(Inspection {
        path: path.to_path_buf(),
        file_name,
        kind,
        size: stat.len(),
        interpreter: if kind == Kind::Script { interpreter(&header) } else { None },
        windowed: kind == Kind::Elf && uses_window(path),
        needs_missing_fuse: kind == Kind::AppImage && appimage::needs_missing_fuse(path),
        processor: processor(&header),
        meta,
    })
}

/// Whether a program uses one of the `WINDOWED` libraries: named among
/// the libraries it loads (in its `.dynstr` section, with the names of
/// what it uses from them). Reads only that part of the file.
fn uses_window(path: &Path) -> bool {
    use object::{Object, ObjectSection};
    let Ok(file) = File::open(path) else { return false };
    let cache = object::read::ReadCache::new(&file);
    let Ok(elf) = object::File::parse(&cache) else { return false };
    let Some(data) = elf.section_by_name(".dynstr").and_then(|section| section.data().ok()) else { return false };
    data.split(|&b| b == 0).any(is_windowed_library)
}

/// Whether `name` is a `WINDOWED` library's file name (`libSDL2-2.0.so.0`).
fn is_windowed_library(name: &[u8]) -> bool {
    WINDOWED.iter().any(|library| name.starts_with(library.as_bytes())) && name.windows(3).any(|w| w == b".so")
}

fn read_header(path: &Path) -> io::Result<Vec<u8>> {
    let mut header = Vec::with_capacity(256);
    File::open(path)?.take(256).read_to_end(&mut header)?;
    Ok(header)
}

/// `#!/usr/bin/env python3` -> `python3`, `#!/bin/sh` -> `sh`.
fn interpreter(header: &[u8]) -> Option<String> {
    let line = header.strip_prefix(b"#!")?.split(|&b| b == b'\n').next()?;
    let line = String::from_utf8_lossy(line);
    let mut words = line.split_whitespace();
    let program = words.next()?.rsplit('/').next()?;
    let program = if program == "env" { words.find(|w| !w.starts_with('-'))? } else { program };
    Some(program.to_string())
}

/// Words in file names that describe the platform, not the app.
const PLATFORM_WORDS: &[&str] = &[
    "x86_64", "x86-64", "amd64", "x64", "aarch64", "arm64", "armhf", "i386", "i686", "linux",
];

/// `Dusklight-v2.0.3-linux-x86_64.AppImage` -> (`Dusklight`, `v2.0.3`).
fn guess_from_file_name(file_name: &str) -> (Option<String>, Option<String>) {
    let mut stem = file_name;
    for ext in [".appimage", ".sh", ".py", ".run", ".bin"] {
        if stem.to_ascii_lowercase().ends_with(ext) {
            stem = &stem[..stem.len() - ext.len()];
            break;
        }
    }
    let words: Vec<&str> = stem.split(['-', ' ']).filter(|w| !w.is_empty()).collect();
    let version_at = words.iter().position(|w| looks_like_version(w));
    let name_words: Vec<&str> = words[..version_at.unwrap_or(words.len())]
        .iter()
        .copied()
        .filter(|w| !PLATFORM_WORDS.contains(&w.to_ascii_lowercase().as_str()))
        .collect();
    let name = (!name_words.is_empty()).then(|| name_words.join("-"));
    let version = version_at.map(|i| words[i].to_string());
    (name, version)
}

/// `1.2.3`, `v0.16.0`, `2.0.0rc1`: starts with a digit and has at least one dot.
fn looks_like_version(word: &str) -> bool {
    let w = word.strip_prefix(['v', 'V']).unwrap_or(word);
    w.starts_with(|c: char| c.is_ascii_digit())
        && w.contains('.')
        && w.chars().all(|c| c.is_ascii_alphanumeric() || ".+_~".contains(c))
}

/// `v2.0.3` -> `2.0.3`, so the same version from different sources compares equal.
pub fn normalize_version(version: &str) -> String {
    let v = version.trim();
    match v.strip_prefix(['v', 'V']) {
        Some(rest) if rest.starts_with(|c: char| c.is_ascii_digit()) => rest.to_string(),
        _ => v.to_string(),
    }
}

/// Set `slot` only if it's still empty, so earlier (better) sources win.
pub fn fill(slot: &mut Option<String>, value: Option<String>) {
    if slot.is_none() {
        *slot = value.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_programs_processor_is_in_its_header() {
        // An ELF header's start: class (32/64-bit), byte order, then its
        // `e_machine` at 18.
        let elf = |bits64: bool, big: bool, machine: u16| {
            let mut header = vec![0u8; 64];
            header[..4].copy_from_slice(b"\x7fELF");
            header[4] = if bits64 { 2 } else { 1 };
            header[5] = if big { 2 } else { 1 };
            let bytes = if big { machine.to_be_bytes() } else { machine.to_le_bytes() };
            header[18..20].copy_from_slice(&bytes);
            header
        };
        assert_eq!(processor(&elf(true, false, 0x3e)), Some("x86_64"));
        assert_eq!(processor(&elf(true, false, 0xb7)), Some("aarch64"));
        assert_eq!(processor(&elf(false, false, 0x28)), Some("arm"));
        assert_eq!(processor(&elf(false, false, 0x03)), Some("x86"));
        assert_eq!(processor(&elf(true, true, 0x16)), Some("s390x"), "big-endian");
        assert_eq!(processor(&elf(true, false, 0x9999)), None, "one Entwine doesn't know");
        assert_eq!(processor(b"#!/bin/sh\n"), None, "not a program");
        assert_eq!(processor(&[0x7f, b'E', b'L', b'F']), None, "cut short");

        // This computer's: nothing to say. Another's: why it won't run.
        let this = std::env::consts::ARCH;
        let other = if this == "aarch64" { "x86_64" } else { "aarch64" };
        assert_eq!(processor_warning(Some(this)), None);
        assert_eq!(processor_warning(None), None);
        let warning = processor_warning(Some(other)).unwrap();
        assert!(warning.contains(&processor_label(other)) && warning.contains(&processor_label(this)) && warning.contains("won't run"), "{warning}");
        assert_eq!(processor_label("aarch64"), "64-bit ARM (aarch64)");
    }

    #[test]
    fn programs_with_a_window_are_told_apart() {
        for name in ["libSDL2-2.0.so.0", "libgtk-3.so.0", "libQt6Gui.so.6", "libX11.so.6", "libvulkan.so.1", "libGL.so.1"] {
            assert!(is_windowed_library(name.as_bytes()), "{name}");
        }
        for name in ["libQt6Core.so.6", "libglib-2.0.so.0", "libGLU", "libssl.so.3", "SDL_CreateWindow", "libX11"] {
            assert!(!is_windowed_library(name.as_bytes()), "{name}");
        }
        assert!(!uses_window(Path::new("/usr/bin/ls")), "a command-line tool");
        assert!(!uses_window(Path::new("/nonexistent")));
    }

    #[test]
    fn file_name_guesses() {
        let guess = |n| guess_from_file_name(n);
        assert_eq!(guess("Dusklight-v2.0.3-linux-x86_64.AppImage"), (Some("Dusklight".into()), Some("v2.0.3".into())));
        assert_eq!(guess("LM-Studio-0.4.13-1-x64.AppImage"), (Some("LM-Studio".into()), Some("0.4.13".into())));
        assert_eq!(guess("qdrant-x86_64.AppImage"), (Some("qdrant".into()), None));
        assert_eq!(guess("backup.sh"), (Some("backup".into()), None));
    }

    #[test]
    fn shebangs() {
        assert_eq!(interpreter(b"#!/usr/bin/env -S python3 -u\n").as_deref(), Some("python3"));
        assert_eq!(interpreter(b"#!/bin/sh\necho hi").as_deref(), Some("sh"));
    }
}
