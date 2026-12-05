//! Archives an app's files can come in (a GitHub release's `.zip` or
//! `.tar.gz`, say): which files are one, and unpacking one into a folder,
//! to be added like a folder.
//!
//! Unpacking never writes outside the folder it's given: names that would
//! (`../`, `/etc/…`) are refused, and so is writing through a link. Links
//! that point out of it (`/home/…`, `../../…`) are refused too, and so is
//! more than `MAX_UNPACKED` (or than the drive has room for).

use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    Tar,
    TarGz,
    TarXz,
    TarZst,
}

/// The file name endings of each format (lowercase).
const ENDINGS: [(&str, Format); 8] = [
    (".zip", Format::Zip),
    (".tar", Format::Tar),
    (".tar.gz", Format::TarGz),
    (".tgz", Format::TarGz),
    (".tar.xz", Format::TarXz),
    (".txz", Format::TarXz),
    (".tar.zst", Format::TarZst),
    (".tzst", Format::TarZst),
];

/// The most an archive is unpacked to. More is likely a mistake, or an
/// archive made to fill the drive.
const MAX_UNPACKED: u64 = 64 << 30;

/// Room left on the drive when unpacking stops for lack of it.
const SPARE: u64 = 256 << 20;

/// The archive format of a file, if it's one: named like one, and starting
/// like one.
pub fn format_of(path: &Path) -> Option<Format> {
    let format = by_name(&path.file_name()?.to_string_lossy())?;
    let mut start = [0u8; 262];
    let mut file = File::open(path).ok()?;
    let mut read = 0;
    while read < start.len() {
        match file.read(&mut start[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(_) => return None,
        }
    }
    let start = &start[..read];
    let ok = match format {
        Format::Zip => start.starts_with(b"PK\x03\x04") || start.starts_with(b"PK\x05\x06"),
        Format::Tar => start.get(257..262) == Some(b"ustar"),
        Format::TarGz => start.starts_with(&[0x1f, 0x8b]),
        Format::TarXz => start.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]),
        Format::TarZst => start.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]),
    };
    ok.then_some(format)
}

fn by_name(name: &str) -> Option<Format> {
    let name = name.to_lowercase();
    // (The longest ending that fits: `.tar.gz` before `.gz`, were it one.)
    ENDINGS.iter().filter(|(ending, _)| name.ends_with(ending) && name.len() > ending.len()).max_by_key(|(ending, _)| ending.len()).map(|(_, format)| *format)
}

/// An archive's name without its ending: `App-1.2-x64.tar.gz` → `App-1.2-x64`.
pub fn stem(name: &str) -> &str {
    let lower = name.to_lowercase();
    match ENDINGS.iter().filter(|(ending, _)| lower.ends_with(ending) && name.len() > ending.len()).map(|(ending, _)| ending.len()).max() {
        Some(len) => &name[..name.len() - len],
        None => name,
    }
}

/// Unpack `archive` into the folder `into` (made if it isn't there). An
/// archive with nothing in it but another archive (as GitHub Actions
/// builds often are) has that one unpacked instead; and when everything
/// is in one folder, that folder's contents are what's in `into`.
/// `progress` hears how much of the archive has been read, of how much:
/// all there is to go by, as what's in a compressed one is only known
/// once it's read. (For an archive in an archive, it's then that one's.)
/// Blocks until it's done (see `gio::spawn_blocking`).
pub fn unpack(archive: &Path, into: &Path, progress: impl Fn(u64, u64)) -> Result<(), String> {
    let shown = archive.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let failed = |e: String| format!("Couldn't unpack {shown}: {e}");
    fs::create_dir_all(into).map_err(|e| failed(e.to_string()))?;
    unpack_one(archive, into, &progress).map_err(failed)?;
    // What macOS adds to archives made there: never part of the app.
    let _ = fs::remove_dir_all(into.join("__MACOSX"));
    let lone = only_entry(into).filter(|path| path.symlink_metadata().is_ok_and(|meta| meta.is_file()) && format_of(path).is_some());
    if let Some(inner) = lone {
        let inner_name = inner.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let aside = into.with_file_name(format!(".{}.{inner_name}", into.file_name().unwrap_or_default().to_string_lossy()));
        fs::rename(&inner, &aside).map_err(|e| failed(e.to_string()))?;
        let result = unpack_one(&aside, into, &progress).map_err(|e| format!("Couldn't unpack {inner_name}, in {shown}: {e}"));
        let _ = fs::remove_file(&aside);
        result?;
    }
    if let Some(folder) = only_entry(into).filter(|path| path.symlink_metadata().is_ok_and(|meta| meta.is_dir())) {
        hoist(&folder, into).map_err(|e| failed(e.to_string()))?;
    }
    Ok(())
}

/// The only thing in `folder`, if there's just one.
fn only_entry(folder: &Path) -> Option<PathBuf> {
    let mut entries = fs::read_dir(folder).ok()?.filter_map(Result::ok);
    let only = entries.next()?;
    entries.next().is_none().then(|| only.path())
}

/// Move what's in `folder` (which is in `into`) up into `into`.
fn hoist(folder: &Path, into: &Path) -> io::Result<()> {
    // Renamed first, so nothing in it can have its name.
    let aside = into.join(format!(".entwine-unpacked-{}", std::process::id()));
    fs::rename(folder, &aside)?;
    for entry in fs::read_dir(&aside)? {
        let entry = entry?;
        fs::rename(entry.path(), into.join(entry.file_name()))?;
    }
    fs::remove_dir(&aside)
}

fn unpack_one(archive: &Path, into: &Path, progress: &dyn Fn(u64, u64)) -> Result<(), String> {
    let format = format_of(archive).ok_or("it isn't an archive that can be unpacked")?;
    let file = File::open(archive).map_err(|e| e.to_string())?;
    let total = file.metadata().map_err(|e| e.to_string())?.len();
    let file = BufReader::new(Counted { inner: file, read: 0, total, progress });
    let mut out = Out::new(into);
    let decoder_failed = |e: io::Error| e.to_string();
    match format {
        Format::Zip => unpack_zip(file, &mut out),
        Format::Tar => unpack_tar(file, &mut out),
        Format::TarGz => unpack_tar(flate2::bufread::MultiGzDecoder::new(file), &mut out),
        Format::TarXz => unpack_tar(liblzma::bufread::XzDecoder::new_multi_decoder(file), &mut out),
        Format::TarZst => unpack_tar(zstd::Decoder::with_buffer(file).map_err(decoder_failed)?, &mut out),
    }?;
    out.finish()
}

fn unpack_zip(file: impl Read + io::Seek, out: &mut Out) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = PathBuf::from(entry.name().map_err(|e| e.to_string())?.into_owned());
        // Made on Windows: no permissions, so readable, and not run.
        let mode = entry.unix_mode().unwrap_or(if entry.is_dir() { 0o755 } else { 0o644 });
        if entry.is_dir() {
            out.dir(&name, mode)?;
        } else if entry.is_symlink() {
            let mut target = String::new();
            entry.read_to_string(&mut target).map_err(|e| e.to_string())?;
            out.symlink(&name, Path::new(&target))?;
        } else {
            out.file(&name, mode, &mut entry)?;
        }
    }
    Ok(())
}

fn unpack_tar(reader: impl Read, out: &mut Out) -> Result<(), String> {
    let mut tar = tar::Archive::new(reader);
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let name = entry.path().map_err(|e| e.to_string())?.into_owned();
        let mode = entry.header().mode().unwrap_or(0o644);
        match entry.header().entry_type() {
            tar::EntryType::Directory => out.dir(&name, mode)?,
            tar::EntryType::Regular | tar::EntryType::Continuous => out.file(&name, mode, &mut entry)?,
            tar::EntryType::Symlink => {
                let target = entry.link_name().map_err(|e| e.to_string())?.ok_or("a link with no target")?.into_owned();
                out.symlink(&name, &target)?;
            }
            // Another name for a file that's in it already: a copy of it.
            tar::EntryType::Link => {
                let target = entry.link_name().map_err(|e| e.to_string())?.ok_or("a link with no target")?.into_owned();
                out.copy(&name, &target, mode)?;
            }
            // Devices, pipes and the like: never part of an app.
            _ => {}
        }
    }
    Ok(())
}

/// An archive file being read, saying how much of it has been (as
/// `unpack` says). (A zip's index, at its end, is read first, and again
/// after: so it's never said to be more than all of it.)
struct Counted<'a> {
    inner: File,
    read: u64,
    total: u64,
    progress: &'a dyn Fn(u64, u64),
}

impl Read for Counted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        (self.progress)(self.read.min(self.total), self.total);
        Ok(n)
    }
}

impl io::Seek for Counted<'_> {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(to)
    }
}

/// Where an archive (or an AppImage: see `appimage::unpack`) is being
/// unpacked, and how much has been.
pub struct Out<'a> {
    root: &'a Path,
    written: u64,
    limit: u64,
    /// Whether `limit` is the room on the drive (else `MAX_UNPACKED`).
    room_is_limit: bool,
}

impl<'a> Out<'a> {
    /// Unpacking into `root`: up to `MAX_UNPACKED`, or the room on its drive.
    pub fn new(root: &'a Path) -> Out<'a> {
        let room = crate::files::free_space(root).map_or(u64::MAX, |free| free.saturating_sub(SPARE));
        Out { root, written: 0, limit: MAX_UNPACKED.min(room), room_is_limit: room < MAX_UNPACKED }
    }

    /// How many bytes have been written.
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Where an entry named `name` goes: `Err` if that's not in `root`,
    /// or would be written through a link. `None` for the root itself.
    fn place(&self, name: &Path) -> Result<Option<PathBuf>, String> {
        let shown = name.display();
        let relative = within(Path::new(""), name).ok_or_else(|| format!("“{shown}” would be put outside the folder it's unpacked into"))?;
        if relative.as_os_str().is_empty() {
            return Ok(None);
        }
        // Each folder on the way there is a real folder (or not there yet).
        let mut folder = self.root.to_path_buf();
        for part in relative.parent().into_iter().flat_map(Path::components) {
            folder.push(part);
            if folder.symlink_metadata().is_ok_and(|meta| meta.file_type().is_symlink()) {
                return Err(format!("“{shown}” would be written through a link"));
            }
        }
        Ok(Some(self.root.join(relative)))
    }

    /// The folder for `path` made, and anything already at `path` that
    /// isn't a folder out of the way (an archive may list a name twice).
    fn ready(path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() => Err(io::Error::other(format!("“{}” is both a folder and a file", path.display()))),
            Ok(_) => fs::remove_file(path),
            Err(_) => Ok(()),
        }
    }

    pub fn dir(&mut self, name: &Path, mode: u32) -> Result<(), String> {
        let Some(path) = self.place(name)? else { return Ok(()) };
        fs::create_dir_all(&path).map_err(|e| e.to_string())?;
        // Always openable and writable by its owner, so it can be moved and
        // removed again.
        fs::set_permissions(&path, fs::Permissions::from_mode((mode & 0o777) | 0o700)).map_err(|e| e.to_string())
    }

    pub fn file(&mut self, name: &Path, mode: u32, content: &mut dyn Read) -> Result<(), String> {
        let Some(path) = self.place(name)? else { return Ok(()) };
        Out::ready(&path).map_err(|e| e.to_string())?;
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(|e| e.to_string())?;
        let left = self.limit - self.written;
        // One byte more than there's room for, to tell if it's too big.
        let copied = io::copy(&mut content.take(left + 1), &mut file).map_err(|e| e.to_string())?;
        self.written += copied;
        if copied > left {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(match self.room_is_limit {
                true => "there isn't enough room on the drive to unpack it".into(),
                false => format!("it unpacks to more than {}", gtk::glib::format_size(MAX_UNPACKED)),
            });
        }
        // Readable and writable by its owner; never set-user-ID and the like.
        fs::set_permissions(&path, fs::Permissions::from_mode((mode & 0o777) | 0o600)).map_err(|e| e.to_string())
    }

    pub fn symlink(&mut self, name: &Path, target: &Path) -> Result<(), String> {
        let Some(path) = self.place(name)? else { return Ok(()) };
        let relative = path.strip_prefix(self.root).unwrap_or(&path);
        if target.is_absolute() || within(relative.parent().unwrap_or(Path::new("")), target).is_none() {
            return Err(format!("the link “{}” points outside the folder it's unpacked into", name.display()));
        }
        Out::ready(&path).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(target, &path).map_err(|e| e.to_string())
    }

    /// Check, once everything's unpacked, that every link really leads
    /// within `root`. Each was checked as it was written, by its text; but a
    /// link can lead through another (`c` → `.`, then `a` → `c/../..`,
    /// which as text stays in, but on disk climbs out).
    pub fn finish(self) -> Result<(), String> {
        let root = fs::canonicalize(self.root).map_err(|e| e.to_string())?;
        let mut folders = vec![self.root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder).map_err(|e| e.to_string())?.filter_map(Result::ok) {
                let Ok(kind) = entry.file_type() else { continue };
                let path = entry.path();
                if kind.is_dir() {
                    folders.push(path);
                } else if kind.is_symlink()
                    // (A link to nothing leads nowhere: nothing to check.)
                    && let Ok(real) = fs::canonicalize(&path)
                    && !real.starts_with(&root)
                {
                    let shown = path.strip_prefix(self.root).unwrap_or(&path).display().to_string();
                    return Err(format!("the link “{shown}” points outside the folder it's unpacked into"));
                }
            }
        }
        Ok(())
    }

    /// `name` as a copy of `target`, a file unpacked already.
    fn copy(&mut self, name: &Path, target: &Path, mode: u32) -> Result<(), String> {
        let from = self.place(target)?.filter(|from| from.symlink_metadata().is_ok_and(|meta| meta.is_file()));
        let from = from.ok_or_else(|| format!("“{}” is another name for “{}”, which isn't in it", name.display(), target.display()))?;
        let mut content = File::open(&from).map_err(|e| e.to_string())?;
        self.file(name, mode, &mut content)
    }
}

/// `path` (relative, from the folder `from`, itself relative to the root)
/// as a path from the root, with `.` and `..` worked out: `None` if it
/// goes outside the root, or isn't relative.
fn within(from: &Path, path: &Path) -> Option<PathBuf> {
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for part in from.components().chain(path.components()) {
        match part {
            Component::Normal(name) => parts.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("entwine-archive-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A `.tar.gz` of `entries`: (name, content, mode), a folder if the
    /// name ends with `/`, a link if the content starts with `->`.
    fn tar_gz(path: &Path, entries: &[(&str, &str, u32)]) {
        let gz = flate2::write::GzEncoder::new(File::create(path).unwrap(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        for (name, content, mode) in entries {
            // Names written as they are: the tar crate won't write a bad one.
            let mut header = tar::Header::new_old();
            header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_mode(*mode);
            let data = if let Some(target) = content.strip_prefix("->") {
                header.set_entry_type(tar::EntryType::Symlink);
                header.as_old_mut().linkname[..target.len()].copy_from_slice(target.as_bytes());
                ""
            } else if name.ends_with('/') {
                header.set_entry_type(tar::EntryType::Directory);
                ""
            } else {
                header.set_entry_type(tar::EntryType::Regular);
                content
            };
            header.set_size(data.len() as u64);
            header.set_cksum();
            tar.append(&header, data.as_bytes()).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    fn zip_of(path: &Path, entries: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, content) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored).unix_permissions(0o755)).unwrap();
            zip.write_all(content).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn archives_are_told_by_name_and_content() {
        assert_eq!(stem("App-1.2-x64.tar.gz"), "App-1.2-x64");
        assert_eq!(stem("App.ZIP"), "App");
        assert_eq!(stem("notes.txt"), "notes.txt");
        let folder = folder("format");
        let zip = folder.join("app.zip");
        zip_of(&zip, &[("app", b"#!/bin/sh\n")]);
        assert_eq!(format_of(&zip), Some(Format::Zip));
        let fake = folder.join("fake.tar.gz");
        fs::write(&fake, "not really").unwrap();
        assert_eq!(format_of(&fake), None, "named like one, but isn't");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn its_folder_is_what_is_unpacked() {
        let folder = folder("unpack");
        let archive = folder.join("App-1.0.tar.gz");
        let entries = [("App-1.0/", "", 0o755), ("App-1.0/app", "#!/bin/sh\n", 0o4755), ("App-1.0/data/notes", "hi", 0o444), ("App-1.0/run", "->app", 0o777)];
        tar_gz(&archive, &entries);
        let into = folder.join("out");
        let said = std::cell::RefCell::new(Vec::new());
        unpack(&archive, &into, |read, total| said.borrow_mut().push((read, total))).unwrap();
        let said = said.into_inner();
        let size = fs::metadata(&archive).unwrap().len();
        assert!(said.windows(2).all(|pair| pair[0].0 <= pair[1].0), "it only goes forward: {said:?}");
        assert_eq!(said.last(), Some(&(size, size)), "all of it, in the end");
        let mode = |name: &str| fs::metadata(into.join(name)).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode("app"), 0o755, "runnable, but not set-user-ID");
        assert_eq!(mode("data/notes"), 0o644, "writable by its owner");
        assert_eq!(fs::read_link(into.join("run")).unwrap(), Path::new("app"));
        assert!(!into.join("App-1.0").exists(), "its one folder's contents");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn an_archive_in_an_archive_is_unpacked_too() {
        let folder = folder("nested");
        let inner = folder.join("App.tar.gz");
        tar_gz(&inner, &[("app", "#!/bin/sh\n", 0o755), ("assets/a", "a", 0o644)]);
        let outer = folder.join("App-Linux.zip");
        zip_of(&outer, &[("App.tar.gz", &fs::read(&inner).unwrap())]);
        let into = folder.join("out");
        unpack(&outer, &into, |_, _| {}).unwrap();
        assert!(into.join("app").is_file() && into.join("assets/a").is_file());
        assert!(!into.join("App.tar.gz").exists());
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn nothing_is_written_outside() {
        let folder = folder("outside");
        let into = folder.join("out");
        for (i, entries) in [
            vec![("../escaped", "x", 0o644)],
            vec![("link", "->../..", 0o777)],
            vec![("link", "->/etc", 0o777)],
            vec![("link", "->.", 0o777), ("link/escaped", "x", 0o644)],
            // In by its text, out on disk: `c` is the folder itself.
            vec![("c", "->.", 0o777), ("a", "->c/..", 0o777)],
        ]
        .iter()
        .enumerate()
        {
            let archive = folder.join(format!("bad{i}.tar.gz"));
            tar_gz(&archive, entries);
            assert!(unpack(&archive, &into.join(i.to_string()), |_, _| {}).is_err(), "{entries:?}");
        }
        assert!(!folder.join("escaped").exists() && !into.join("escaped").exists());
        fs::remove_dir_all(&folder).unwrap();
    }
}
