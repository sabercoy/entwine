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

/// Everything we could find out about an executable. Every field is optional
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
    pub meta: Metadata,
}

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
        meta,
    })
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

/// Any github.com URL inside a repo -> the repo's root URL.
pub fn github_repo(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://github.com/").or_else(|| url.strip_prefix("http://github.com/"))?;
    let mut parts = rest.split(['/', '?', '#']).filter(|p| !p.is_empty());
    let owner = parts.next()?;
    let repo = parts.next()?.trim_end_matches(".git");
    Some(format!("https://github.com/{owner}/{repo}"))
}

/// `https://github.com/owner/repo` -> `https://github.com/owner.png` (their avatar).
pub fn github_avatar(url: &str) -> Option<String> {
    let repo = github_repo(url)?;
    let owner = repo.trim_start_matches("https://github.com/").split('/').next()?;
    Some(format!("https://github.com/{owner}.png"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_name_guesses() {
        let guess = |n| guess_from_file_name(n);
        assert_eq!(guess("Dusklight-v2.0.3-linux-x86_64.AppImage"), (Some("Dusklight".into()), Some("v2.0.3".into())));
        assert_eq!(guess("LM-Studio-0.4.13-1-x64.AppImage"), (Some("LM-Studio".into()), Some("0.4.13".into())));
        assert_eq!(guess("qdrant-x86_64.AppImage"), (Some("qdrant".into()), None));
        assert_eq!(guess("backup.sh"), (Some("backup".into()), None));
    }

    #[test]
    fn github_urls() {
        assert_eq!(github_repo("https://github.com/storytold/photocraft/issues").as_deref(), Some("https://github.com/storytold/photocraft"));
        assert_eq!(github_repo("https://example.com/x/y"), None);
        assert_eq!(github_avatar("https://github.com/storytold/photocraft").as_deref(), Some("https://github.com/storytold.png"));
    }

    #[test]
    fn shebangs() {
        assert_eq!(interpreter(b"#!/usr/bin/env -S python3 -u\n").as_deref(), Some("python3"));
        assert_eq!(interpreter(b"#!/bin/sh\necho hi").as_deref(), Some("sh"));
    }
}
