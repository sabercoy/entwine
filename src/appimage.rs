//! Read the metadata packed inside a type 2 AppImage, without running it.
//!
//! A type 2 AppImage is a small ELF "runtime" program with a filesystem
//! image appended right after it: SquashFS, or with newer runtimes, DwarFS
//! (see `Image`). We look at:
//! - the runtime's `.upd_info` ELF section: the update source, e.g.
//!   `gh-releases-zsync|owner|repo|latest|App-*-x86_64.AppImage.zsync`
//! - inside the image:
//!   - the `.desktop` file at the root (name, version, icon name)
//!   - AppStream metainfo in `usr/share/metainfo/` (id, name, version, URLs)
//!   - `resources/app-update.yml`, which Electron apps use for auto-updates:
//!     where their releases are (a GitHub repository, or an updater feed)
//!   - `resources/app.asar`'s `package.json`: an Electron app's version
//!   - the icon (`.DirIcon`, or the one the .desktop file names)

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufReader, Read};
use std::os::unix::fs::FileExt;
use std::path::{Component, Path, PathBuf};

use backhand::{FilesystemReader, InnerNode, SquashfsFileReader};
use dwarfs::archive::IsInode;
use dwarfs::AsChunks;
use dwarfs::positioned_io::Slice;
use gtk::glib;
use object::read::ReadCache;
use object::{Object, ObjectSection};
use quick_xml::events::Event;

use crate::inspect::{IconData, Metadata, fill};
use crate::releases::repository;

/// "Any kind of error". Lets `?` pass up I/O, ELF, SquashFS and DwarFS
/// errors alike.
type Error = Box<dyn std::error::Error>;

const MAX_TEXT: u64 = 1024 * 1024;
const MAX_ICON: u64 = 4 * 1024 * 1024;

pub fn read_metadata(path: &Path) -> Result<Metadata, Error> {
    let mut meta = Metadata::default();
    let file = File::open(path)?;

    // The order of the `fill` calls below sets priority: the first source to
    // provide a value wins.
    // (A runtime whose sections can't be read loses only this.)
    if let Ok(Some(info)) = update_info(&file) {
        apply_update_info(&mut meta, &info);
    }

    let image = Image::open(file)?;
    let tree = Tree::new(&image);

    if let Some(text) = tree.find_text(|p| p.starts_with("/resources") && p.ends_with("app-update.yml")) {
        apply_electron_update(&mut meta, &text);
    }

    let appstream = tree
        .find_text(|p| {
            (p.starts_with("/usr/share/metainfo/") || p.starts_with("/usr/share/appdata/"))
                && p.extension().is_some_and(|e| e == "xml")
        })
        .map(|xml| AppStream::parse(&xml))
        .unwrap_or_default();

    let desktop_path = tree.find(|p| p.parent() == Some(Path::new("/")) && p.extension().is_some_and(|e| e == "desktop"));
    let desktop = desktop_path.and_then(|p| tree.read_text(p)).map(|t| DesktopEntry::parse(&t)).unwrap_or_default();

    // URLs first: the lines after this *move* fields out of `appstream`, and
    // Rust won't let us call methods on it once it's partly moved out.
    fill(&mut meta.homepage_url, appstream.url("homepage"));
    for kind in ["vcs-browser", "bugtracker", "help", "homepage"] {
        fill(&mut meta.source_url, appstream.url(kind).as_deref().and_then(repository));
    }
    fill(&mut meta.app_id, appstream.id.map(|id| id.trim_end_matches(".desktop").to_string()));
    fill(&mut meta.app_id, desktop_path.and_then(|p| Some(p.file_stem()?.to_string_lossy().into_owned())));
    fill(&mut meta.name, appstream.name);
    fill(&mut meta.name, desktop.name);
    fill(&mut meta.version, appstream.version);
    // (An Electron app's own, before its `.desktop` file's: that can be a
    // build's ID, not a version.)
    let electron = tree.electron_package();
    fill(&mut meta.version, electron.as_ref().and_then(|package| package["version"].as_str().map(String::from)));
    fill(&mut meta.version, desktop.version);
    fill(&mut meta.summary, appstream.summary);
    fill(&mut meta.summary, desktop.comment);

    if let Some(package) = &electron {
        meta.window_class = tree.electron_runtime(package).and_then(|runtime| electron_window_class(package, &runtime));
    }

    meta.icon_name = desktop.icon.as_deref().and_then(crate::icon_theme::name_of);
    meta.icon = tree.find_icon(desktop.icon.as_deref()).map(IconData);
    Ok(meta)
}

/// What an Electron app's window is called (see `Metadata::window_class`),
/// as the Electron it's built on (`runtime`) names it, from its
/// `package.json`. From Electron 41.5.1 and 42: its `desktopName`, else its
/// product name made into an ID (`Comfy Desktop`: `comfy-desktop`). Before
/// that, its product name as it is. (Electron 41.0 to 41.5.0 call its window
/// after its program on Wayland, as its own entry's usually named; on X11
/// it's still the product name.)
fn electron_window_class(package: &serde_json::Value, runtime: &str) -> Option<String> {
    let text = |key: &str| package[key].as_str().map(str::trim).filter(|text| !text.is_empty());
    let name = text("productName").or(text("name"))?;
    if crate::version::compare(runtime, "41.5.1")? == std::cmp::Ordering::Less {
        return Some(name.to_string());
    }
    if let Some(desktop) = text("desktopName") {
        return Some(desktop.trim_end_matches(".desktop").to_string());
    }
    let id = electron_id(name);
    (!id.is_empty()).then_some(id)
}

/// A name made into an ID, as Electron makes one: letters without their
/// accents, in lower case, with a `-` for each run of anything else.
fn electron_id(name: &str) -> String {
    let plain: String = glib::normalize(name, glib::NormalizeMode::All)
        .chars()
        .filter(|c| !matches!(*c as u32, 0x300..=0x36f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x20d0..=0x20ff | 0xfe20..=0xfe2f))
        .collect();
    let mut id = String::new();
    for c in plain.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            id.push(c);
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    id.trim_end_matches('-').to_string()
}

/// The `.desktop` file packed at the root of an AppImage, as it is.
pub fn read_desktop_entry(path: &Path) -> Option<String> {
    let image = Image::open(File::open(path).ok()?).ok()?;
    let tree = Tree::new(&image);
    let desktop = tree.find(|p| p.parent() == Some(Path::new("/")) && p.extension().is_some_and(|e| e == "desktop"))?;
    tree.read_text(desktop)
}

/// The program an unpacked AppImage is run by, at the top of what's in it:
/// what its runtime runs once it's mounted.
pub const APP_RUN: &str = "AppRun";

/// Whether an AppImage can't run here as it is: its runtime (an older
/// one) loads FUSE 2's library to mount itself, and this computer doesn't
/// have it, or has no FUSE at all. Unpacked, it runs all the same.
pub fn needs_missing_fuse(path: &Path) -> bool {
    loads_libfuse2(path) && !fuse2_here()
}

/// What an older runtime loads to mount its AppImage. (A newer one has
/// FUSE built in, and works with FUSE 3's `fusermount3`.)
const LIBFUSE2: &[u8] = b"libfuse.so.2";

/// Whether an AppImage's runtime loads FUSE 2's library: it names it.
fn loads_libfuse2(path: &Path) -> bool {
    let Ok(file) = File::open(path) else { return false };
    let Ok((offset, _)) = image_offset(&file) else { return false };
    // (A runtime is a few hundred KB; more is something else.)
    let mut runtime = Vec::new();
    if file.take(offset.min(8 << 20)).read_to_end(&mut runtime).is_err() {
        return false;
    }
    runtime.windows(LIBFUSE2.len()).any(|window| window == LIBFUSE2)
}

/// Whether an older AppImage runtime could mount itself here: there's FUSE
/// (`/dev/fuse`), and FUSE 2's library, where the system's libraries are
/// found (`ld.so.cache` lists them all) or in one of the usual folders.
/// Looked for once.
fn fuse2_here() -> bool {
    static HERE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HERE.get_or_init(|| {
        let listed = std::fs::read("/etc/ld.so.cache").is_ok_and(|cache| {
            let name = [LIBFUSE2, b"\0"].concat();
            cache.windows(name.len()).any(|window| window == name)
        });
        let in_folder = |folder: &Path| folder.join(std::str::from_utf8(LIBFUSE2).unwrap_or_default()).exists();
        // Each folder, and those in it: `x86_64-linux-gnu`, say.
        let found = ["/usr/lib64", "/usr/lib", "/lib64", "/lib", "/usr/local/lib"].iter().map(Path::new).any(|folder| {
            in_folder(folder)
                || std::fs::read_dir(folder).is_ok_and(|entries| entries.filter_map(Result::ok).any(|entry| in_folder(&entry.path())))
        });
        Path::new("/dev/fuse").exists() && (listed || found)
    })
}

/// Unpack what's in a type 2 AppImage into the folder `into` (made if it
/// isn't there), as its runtime would mount it: then `APP_RUN`, in it,
/// runs it without FUSE. As careful as unpacking an archive (see
/// `archive::Out`): nothing is written outside `into`, or through a link,
/// and no link points out of it. `progress` hears how many bytes of how
/// many are done. Blocks until it's done (see `gio::spawn_blocking`).
pub fn unpack(path: &Path, into: &Path, progress: impl Fn(u64, u64)) -> Result<(), String> {
    let shown = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let failed = |e: String| format!("Couldn't unpack {shown}: {e}");
    let file = File::open(path).map_err(|e| failed(e.to_string()))?;
    let image = Image::open(file).map_err(|e| failed(e.to_string()))?;
    let tree = Tree::new(&image);
    std::fs::create_dir_all(into).map_err(|e| failed(e.to_string()))?;
    let total: u64 = tree.nodes.values().map(|node| if let Kind::File(file) = node.kind { tree.size(file) } else { 0 }).sum();
    let mut out = crate::archive::Out::new(into);
    // (In order of their paths: each folder before what's in it.)
    for (path, node) in &tree.nodes {
        // (Its paths start at its root, `/`.)
        let name = path.strip_prefix("/").unwrap_or(path);
        match &node.kind {
            Kind::Dir => out.dir(name, node.mode),
            Kind::File(file) => out.file(name, node.mode, &mut tree.reader(*file)),
            Kind::Symlink(target) => out.symlink(name, target),
            // Devices, pipes and the like: never part of an app.
            Kind::Other => Ok(()),
        }
        .map_err(failed)?;
        progress(out.written(), total);
    }
    out.finish().map_err(failed)?;
    if into.join(APP_RUN).symlink_metadata().is_err() {
        return Err(failed(format!("there's no {APP_RUN} in it, to run it by")));
    }
    Ok(())
}

/// The string in the runtime's `.upd_info` ELF section, if it has one.
fn update_info(file: &File) -> Result<Option<String>, Error> {
    // ReadCache reads only the parts of the file `object` asks for, rather
    // than loading a possibly huge AppImage into memory.
    let cache = ReadCache::new(file);
    let elf = object::File::parse(&cache)?;
    let Some(section) = elf.section_by_name(".upd_info") else { return Ok(None) };
    let data = section.data()?;
    let text = data.split(|&b| b == 0).next().unwrap_or_default();
    let text = String::from_utf8_lossy(text).trim().to_string();
    Ok((!text.is_empty()).then_some(text))
}

fn apply_update_info(meta: &mut Metadata, info: &str) {
    let parts: Vec<&str> = info.split('|').collect();
    match parts.as_slice() {
        [method, owner, repo, tag, pattern] if method.starts_with("gh-releases") => {
            meta.source_url = Some(format!("https://github.com/{owner}/{repo}"));
            meta.asset_pattern = Some(pattern.trim_end_matches(".zsync").to_string());
            // `latest` is the latest full release; these take pre-releases too.
            meta.pre_releases = matches!(*tag, "latest-pre" | "latest-all");
        }
        ["zsync", url] => meta.source_url = Some(url.to_string()),
        _ => {}
    }
}

/// Electron's `app-update.yml` is flat `key: value` lines, saying where
/// its updater looks: `provider: github`, with `owner` and `repo`; or for
/// an updater feed (see `releases::Feed`) on a server of the app's own,
/// `provider: generic` and its `url`, or on Amazon S3 or DigitalOcean
/// Spaces, where the feed's address is made from their `bucket` (or
/// `name`), `region` and `path`.
fn apply_electron_update(meta: &mut Metadata, yaml: &str) {
    fill(&mut meta.source_url, electron_source(yaml));
}

/// Where `app-update.yml` (see `apply_electron_update`) says an app's
/// updates are: its GitHub repository, or its feed's address.
fn electron_source(yaml: &str) -> Option<String> {
    let values: HashMap<&str, &str> = yaml
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim(), v.trim().trim_matches(['"', '\''])))
        .collect();
    let get = |key: &str| values.get(key).copied().filter(|value| !value.is_empty());
    let folder = match get("provider")? {
        "github" => return Some(format!("https://github.com/{}/{}", get("owner")?, get("repo")?)),
        "generic" => get("url")?.to_string(),
        "s3" => {
            let bucket = get("bucket")?;
            let host = match (get("endpoint"), get("region")) {
                (Some(endpoint), _) => format!("{}/{bucket}", endpoint.trim_end_matches('/')),
                (None, Some(region)) => format!("https://{bucket}.s3.{region}.amazonaws.com"),
                (None, None) => format!("https://{bucket}.s3.amazonaws.com"),
            };
            with_path(host, get("path"))
        }
        "spaces" => with_path(format!("https://{}.{}.digitaloceanspaces.com", get("name")?, get("region")?), get("path")),
        // Others (Keygen, private GitHub, an app's own) need signing in, or
        // aren't known.
        _ => return None,
    };
    // Its channel's feed, for this computer's processor (as the updater
    // names it: `latest-linux.yml`, `beta-linux-arm64.yml`).
    let channel = get("channel").unwrap_or("latest");
    let processor = match std::env::consts::ARCH {
        "aarch64" => "-arm64",
        "arm" => "-armv7l",
        _ => "",
    };
    // (Not one over plain http: see `releases::is_feed`.)
    Some(format!("{}/{channel}-linux{processor}.yml", folder.trim_end_matches('/'))).filter(|url| crate::releases::is_feed(url))
}

/// A folder's address with `path` (a folder in it) after it, if there's one.
fn with_path(host: String, path: Option<&str>) -> String {
    match path.map(|path| path.trim_matches('/')).filter(|path| !path.is_empty()) {
        Some(path) => format!("{host}/{path}"),
        None => host,
    }
}

/// How an AppImage's files are packed, after its runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    SquashFs,
    /// What newer runtimes (`uruntime`) can pack them with instead.
    DwarFs,
}

/// The image starts where the runtime ELF ends: just after its section
/// header table. Read that from the ELF header, and which image it is
/// from its magic bytes ("hsqs", or "DWARFS").
fn image_offset(file: &File) -> Result<(u64, Format), Error> {
    let mut h = [0u8; 64];
    file.read_exact_at(&mut h, 0)?;
    let little_endian = h[5] == 1;
    let uint = |at: usize, len: usize| -> u64 {
        let bytes = &h[at..at + len];
        let fold = |acc: u64, &b: &u8| acc << 8 | b as u64;
        if little_endian { bytes.iter().rev().fold(0, fold) } else { bytes.iter().fold(0, fold) }
    };
    let offset = match h[4] {
        2 => uint(0x28, 8) + uint(0x3A, 2) * uint(0x3C, 2), // 64-bit ELF
        1 => uint(0x20, 4) + uint(0x2E, 2) * uint(0x30, 2), // 32-bit ELF
        _ => return Err("unknown ELF class".into()),
    };
    let mut magic = [0u8; 6];
    file.read_exact_at(&mut magic, offset)?;
    match &magic {
        [b'h', b's', b'q', b's', ..] => Ok((offset, Format::SquashFs)),
        b"DWARFS" => Ok((offset, Format::DwarFs)),
        _ => Err("no SquashFS or DwarFS image after the AppImage runtime".into()),
    }
}

/// What's packed in an AppImage, opened to be read.
enum Image {
    Squash(FilesystemReader<'static>),
    Dwarf(Box<Dwarf>),
}

/// A DwarFS image: its index (all its paths), and its files' contents,
/// which are read through a cache of its blocks (hence `RefCell`).
struct Dwarf {
    index: dwarfs::ArchiveIndex,
    archive: RefCell<dwarfs::Archive<Slice<File>>>,
}

impl Image {
    fn open(file: File) -> Result<Image, Error> {
        Ok(match image_offset(&file)? {
            (offset, Format::SquashFs) => Image::Squash(FilesystemReader::from_reader_with_offset(BufReader::new(file), offset)?),
            (offset, Format::DwarFs) => {
                let (index, archive) = dwarfs::Archive::new(Slice::new_to_end(file, offset)?)?;
                Image::Dwarf(Box::new(Dwarf { index, archive: RefCell::new(archive) }))
            }
        })
    }
}

/// An entry in an image: its permissions, and what it is.
struct Node<'a> {
    mode: u32,
    kind: Kind<'a>,
}

enum Kind<'a> {
    Dir,
    File(Content<'a>),
    /// Where it points, as it says.
    Symlink(PathBuf),
    /// Devices, pipes and the like.
    Other,
}

/// A file's contents, to be read from its image.
#[derive(Clone, Copy)]
enum Content<'a> {
    Squash(&'a SquashfsFileReader),
    Dwarf(dwarfs::File<'a>),
}

/// What's in an image, indexed by path (paths start with `/`), in order of
/// their paths.
struct Tree<'a> {
    image: &'a Image,
    nodes: BTreeMap<PathBuf, Node<'a>>,
}

impl<'a> Tree<'a> {
    fn new(image: &'a Image) -> Self {
        let mut nodes = BTreeMap::new();
        match image {
            Image::Squash(fs) => {
                for node in fs.files() {
                    let kind = match &node.inner {
                        InnerNode::Dir(_) => Kind::Dir,
                        InnerNode::File(file) => Kind::File(Content::Squash(file)),
                        InnerNode::Symlink(link) => Kind::Symlink(link.link.clone()),
                        _ => Kind::Other,
                    };
                    nodes.insert(node.fullpath.clone(), Node { mode: u32::from(node.header.permissions), kind });
                }
            }
            Image::Dwarf(dwarf) => {
                let root = dwarf.index.root();
                nodes.insert(PathBuf::from("/"), Node { mode: dwarf_mode(root.metadata()), kind: Kind::Dir });
                let mut folders = vec![(PathBuf::from("/"), root)];
                while let Some((at, folder)) = folders.pop() {
                    for entry in folder.entries() {
                        let path = at.join(entry.name());
                        let inode = entry.inode();
                        let kind = match inode.classify() {
                            dwarfs::InodeKind::Directory(dir) => {
                                folders.push((path.clone(), dir));
                                Kind::Dir
                            }
                            dwarfs::InodeKind::File(file) => Kind::File(Content::Dwarf(file)),
                            dwarfs::InodeKind::Symlink(link) => Kind::Symlink(PathBuf::from(link.target())),
                            _ => Kind::Other,
                        };
                        nodes.insert(path, Node { mode: dwarf_mode(inode.metadata()), kind });
                    }
                }
            }
        }
        Tree { image, nodes }
    }

    /// First path (alphabetically, so results are repeatable) matching `test`.
    fn find(&self, test: impl Fn(&Path) -> bool) -> Option<&Path> {
        self.nodes.keys().map(PathBuf::as_path).find(|p| test(p))
    }

    /// The file at `path` (not followed through a link).
    fn file(&self, path: &Path) -> Option<Content<'a>> {
        match self.nodes.get(path)?.kind {
            Kind::File(file) => Some(file),
            _ => None,
        }
    }

    /// A file's contents, read as they're needed.
    fn reader(&self, file: Content<'a>) -> Box<dyn Read + 'a> {
        match (file, self.image) {
            (Content::Squash(file), Image::Squash(fs)) => Box::new(fs.file(file).reader()),
            (Content::Dwarf(file), Image::Dwarf(dwarf)) => Box::new(DwarfReader { archive: &dwarf.archive, chunks: file.as_chunks(), chunk: None, at: 0 }),
            // (A file's always from its tree's own image.)
            _ => Box::new(std::io::empty()),
        }
    }

    /// How big a file is.
    fn size(&self, file: Content<'a>) -> u64 {
        match file {
            Content::Squash(file) => file.file_len() as u64,
            Content::Dwarf(file) => file.as_chunks().total_size(),
        }
    }

    /// An Electron app's `package.json`, in `resources/app.asar`. An asar
    /// archive is an index (JSON), then the files: only as much as
    /// `package.json` is read, if that's near the start (it's read through,
    /// not jumped to: the AppImage is compressed).
    fn electron_package(&self) -> Option<serde_json::Value> {
        /// How far into the archive `package.json` may be.
        const MAX_READ: u64 = 16 << 20;
        let file = self.file(Path::new("/resources/app.asar"))?;
        let mut reader = self.reader(file).take(MAX_READ);
        // Its header: 4 bytes, the size of what follows it up to the
        // files, 4 more, and the index's length.
        let mut header = [0u8; 16];
        reader.read_exact(&mut header).ok()?;
        let word = |at: usize| u64::from(u32::from_le_bytes(header[at..at + 4].try_into().unwrap_or_default()));
        let (files_at, index_length) = (8 + word(4), word(12));
        let mut index = vec![0; usize::try_from(index_length).ok()?];
        reader.read_exact(&mut index).ok()?;
        let index: serde_json::Value = serde_json::from_slice(&index).ok()?;
        let entry = &index["files"]["package.json"];
        // (One left beside the archive, unpacked: rare, and not looked for.)
        let offset: u64 = entry["offset"].as_str()?.parse().ok()?;
        let size = entry["size"].as_u64().filter(|size| *size <= MAX_TEXT)?;
        let skip = (files_at + offset).checked_sub(16 + index_length)?;
        std::io::copy(&mut (&mut reader).take(skip), &mut std::io::sink()).ok()?;
        let mut package = vec![0; usize::try_from(size).ok()?];
        reader.read_exact(&mut package).ok()?;
        serde_json::from_slice(&package).ok()
    }

    /// The version of Electron an app's built on, as its program says
    /// (`Electron/45.3.2`, in its user agent). Its program is what `AppRun`
    /// starts (`BIN="$APPDIR/…"`), else named like its package. Only its
    /// start is read: the text is early in it.
    fn electron_runtime(&self, package: &serde_json::Value) -> Option<String> {
        /// How far into the program to look.
        const MAX_READ: u64 = 64 << 20;
        const MARK: &[u8] = b"Electron/";
        let from_app_run = self.read_text(Path::new("/AppRun")).and_then(|script| {
            script.lines().find_map(|line| {
                let name = line.trim().strip_prefix("BIN=")?.trim_matches(['"', '\'']).strip_prefix("$APPDIR/")?;
                (!name.is_empty() && !name.contains(['/', '$'])).then(|| name.to_string())
            })
        });
        let name = from_app_run.or_else(|| package["name"].as_str().map(String::from))?;
        let file = self.file(&Path::new("/").join(&name))?;
        let mut reader = self.reader(file).take(MAX_READ);
        let mut buffer = Vec::with_capacity(1 << 20);
        let mut chunk = vec![0; 1 << 20];
        loop {
            let read = reader.read(&mut chunk).ok()?;
            if read == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(at) = buffer.windows(MARK.len()).position(|window| window == MARK) {
                let rest = &buffer[at + MARK.len()..];
                let length = rest.iter().take_while(|b| b.is_ascii_digit() || **b == b'.').count();
                // (Read on, if the version's cut off at the chunk's end.)
                if length < rest.len() {
                    let version = std::str::from_utf8(&rest[..length]).ok()?.trim_end_matches('.');
                    return version.contains('.').then(|| version.to_string());
                }
            }
            // Only the end's kept: the mark may start in it.
            let keep = buffer.len().saturating_sub(MARK.len() + 32);
            buffer.drain(..keep);
        }
    }

    fn find_text(&self, test: impl Fn(&Path) -> bool) -> Option<String> {
        self.read_text(self.find(test)?)
    }

    fn read_text(&self, path: &Path) -> Option<String> {
        String::from_utf8(self.read(path, MAX_TEXT)?).ok()
    }

    /// Read a file's contents, following symlinks within the image.
    fn read(&self, path: &Path, limit: u64) -> Option<Vec<u8>> {
        let mut path = path.to_path_buf();
        for _ in 0..8 {
            match &self.nodes.get(path.as_path())?.kind {
                Kind::File(file) => {
                    let mut bytes = Vec::new();
                    self.reader(*file).take(limit).read_to_end(&mut bytes).ok()?;
                    return Some(bytes);
                }
                Kind::Symlink(target) => path = resolve_link(&path, target),
                _ => return None,
            }
        }
        None // symlink loop
    }

    fn find_icon(&self, icon_name: Option<&str>) -> Option<Vec<u8>> {
        let mut candidates = vec![PathBuf::from("/.DirIcon")];
        if let Some(name) = icon_name {
            for ext in ["png", "svg"] {
                candidates.push(format!("/{name}.{ext}").into());
                for size in ["256x256", "512x512", "128x128", "scalable"] {
                    candidates.push(format!("/usr/share/icons/hicolor/{size}/apps/{name}.{ext}").into());
                }
            }
        }
        candidates.iter().find_map(|p| self.read(p, MAX_ICON))
    }
}

/// A DwarFS entry's permissions (and setuid and the like, as SquashFS's
/// are).
fn dwarf_mode(meta: dwarfs::InodeMetadata) -> u32 {
    meta.file_type_mode().mode_bits()
}

/// A DwarFS file's contents, read a chunk at a time: a file is a list of
/// chunks (shared between files with the same parts), each in one of the
/// image's compressed blocks, which the archive keeps a cache of.
struct DwarfReader<'a> {
    archive: &'a RefCell<dwarfs::Archive<Slice<File>>>,
    chunks: dwarfs::archive::ChunkIter<'a>,
    /// The chunk being read, and how far into it.
    chunk: Option<dwarfs::archive::Chunk<'a>>,
    at: usize,
}

impl Read for DwarfReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let chunk = match self.chunk {
                Some(chunk) => chunk,
                None => {
                    let Some(next) = self.chunks.next() else { return Ok(0) };
                    self.at = 0;
                    *self.chunk.insert(next)
                }
            };
            let mut archive = self.archive.borrow_mut();
            let bytes = chunk.read_cached(&mut archive)?;
            let rest = &bytes[self.at.min(bytes.len())..];
            if rest.is_empty() {
                self.chunk = None;
                continue;
            }
            let n = rest.len().min(buf.len());
            buf[..n].copy_from_slice(&rest[..n]);
            self.at += n;
            return Ok(n);
        }
    }
}

/// Where a symlink at `from` pointing to `target` leads, as a clean absolute
/// path inside the image (`..` can't climb out of it).
fn resolve_link(from: &Path, target: &Path) -> PathBuf {
    let joined = if target.is_absolute() { target.to_path_buf() } else { from.parent().unwrap_or(Path::new("/")).join(target) };
    let mut clean = PathBuf::from("/");
    for part in joined.components() {
        match part {
            Component::Normal(name) => clean.push(name),
            Component::ParentDir => {
                clean.pop();
            }
            _ => {}
        }
    }
    clean
}

#[derive(Default)]
struct DesktopEntry {
    name: Option<String>,
    version: Option<String>,
    comment: Option<String>,
    icon: Option<String>,
}

impl DesktopEntry {
    /// .desktop files are "key files"; GLib already has a parser for them.
    fn parse(text: &str) -> Self {
        let file = glib::KeyFile::new();
        if file.load_from_data(text, glib::KeyFileFlags::NONE).is_err() {
            return Self::default();
        }
        let get = |key| file.string("Desktop Entry", key).ok().map(String::from);
        DesktopEntry {
            name: get("Name"),
            version: get("X-AppImage-Version"),
            comment: get("Comment"),
            icon: get("Icon"),
        }
    }
}

#[derive(Default)]
struct AppStream {
    id: Option<String>,
    name: Option<String>,
    summary: Option<String>,
    version: Option<String>,
    /// `(type, url)` pairs, e.g. `("homepage", "https://...")`.
    urls: Vec<(String, String)>,
}

impl AppStream {
    fn url(&self, kind: &str) -> Option<String> {
        self.urls.iter().find(|(k, _)| k == kind).map(|(_, url)| url.clone())
    }

    /// Pull out the few fields we want, walking the XML as a stream of
    /// start-tag / text / end-tag events.
    fn parse(xml: &str) -> Self {
        let mut out = AppStream::default();
        let mut reader = quick_xml::Reader::from_str(xml);
        let mut stack: Vec<String> = Vec::new(); // names of the currently open elements
        let mut text = String::new();
        let mut translated = false; // inside an element with xml:lang (skip those)
        let mut url_kind = String::new();

        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) => {
                    let name = e.local_name().as_ref().to_string();
                    let attr = |key| e.try_get_attribute(key).ok().flatten().map(|a| a.value.into_owned());
                    translated = attr("xml:lang").is_some();
                    if name == "url" {
                        url_kind = attr("type").unwrap_or_default();
                    }
                    if name == "release" && stack == ["component", "releases"] {
                        fill(&mut out.version, attr("version"));
                    }
                    stack.push(name);
                    text.clear();
                }
                Ok(Event::Empty(e)) => {
                    // A self-closing tag, e.g. <release version="1.2" date="..."/>.
                    if e.local_name().as_ref() == "release" && stack == ["component", "releases"] {
                        let version = e.try_get_attribute("version").ok().flatten().map(|a| a.value.into_owned());
                        fill(&mut out.version, version);
                    }
                }
                Ok(Event::Text(t)) => text.push_str(&t.xml10_content()),
                Ok(Event::CData(t)) => text.push_str(&t.xml10_content()),
                Ok(Event::GeneralRef(r)) => {
                    // `&amp;` and friends arrive as separate events.
                    let name = r.xml10_content();
                    if let Ok(Some(c)) = r.resolve_char_ref() {
                        text.push(c);
                    } else if let Some(s) = quick_xml::escape::resolve_predefined_entity(&name) {
                        text.push_str(s);
                    }
                }
                Ok(Event::End(_)) => {
                    let value = Some(text.trim().to_string());
                    let path: Vec<&str> = stack.iter().map(String::as_str).collect();
                    match path.as_slice() {
                        ["component", "id"] => fill(&mut out.id, value),
                        ["component", "name"] if !translated => fill(&mut out.name, value),
                        ["component", "summary"] if !translated => fill(&mut out.summary, value),
                        ["component", "url"] => out.urls.push((url_kind.clone(), text.trim().to_string())),
                        _ => {}
                    }
                    stack.pop();
                    text.clear();
                    translated = false;
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
        out
    }
}

/// Write a small type 2 AppImage for tests: an ELF header (with
/// `runtime` after it, as its runtime), then a SquashFS image of `files`
/// (path, contents, permissions) and `links` (path, target).
#[cfg(test)]
pub fn write_fake(path: &Path, runtime: &[u8], files: &[(&str, &[u8], u16)], links: &[(&str, &str)]) {
    use backhand::{FilesystemWriter, NodeHeader};
    let mut fs = FilesystemWriter::default();
    fs.set_root_mode(0o755);
    let mut folder = |name: &str| {
        if let Some(parent) = Path::new(name).parent().filter(|parent| !parent.as_os_str().is_empty()) {
            let _ = fs.push_dir_all(parent, NodeHeader::new(0o755, 0, 0, 0));
        }
    };
    for name in files.iter().map(|file| file.0).chain(links.iter().map(|link| link.0)) {
        folder(name);
    }
    for (name, contents, mode) in files {
        fs.push_file(std::io::Cursor::new(contents.to_vec()), name, NodeHeader::new(*mode, 0, 0, 0)).unwrap();
    }
    for (name, target) in links {
        fs.push_symlink(*target, name, NodeHeader::new(0o777, 0, 0, 0)).unwrap();
    }
    let mut image = std::io::Cursor::new(Vec::new());
    fs.write(&mut image).unwrap();
    write_with_runtime(path, runtime, image.get_ref());
}

/// Write an AppImage for tests: an ELF header, `runtime` after it, then
/// `image`.
#[cfg(test)]
fn write_with_runtime(path: &Path, runtime: &[u8], image: &[u8]) {
    // 64-bit, little-endian, "AI" type 2; no section headers, so the
    // image starts where they would (`image_offset`).
    let mut header = vec![0u8; 64];
    header[..11].copy_from_slice(b"\x7fELF\x02\x01\x01\0AI\x02");
    header[0x28..0x30].copy_from_slice(&(64 + runtime.len() as u64).to_le_bytes());
    header[0x34] = 64; // the header's size
    header[0x3A] = 64; // a section header's
    let bytes = [header.as_slice(), runtime, image].concat();
    std::fs::write(path, bytes).unwrap();
}

/// A small DwarFS image, made by `dwarfs-enc` (as `mkdwarfs` would):
/// `AppRun` (755), `org.example.Dwarf.desktop`, `dwarf.png` and
/// `.DirIcon` linking to it, `usr/bin/dwarf` (755), and AppStream
/// metainfo for `org.example.Dwarf` 3.1.4, from `codeberg.org/example/dwarf`.
#[cfg(test)]
const DWARFS_IMAGE: &[u8] = include_bytes!("../data/test-dwarfs.img");

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn appstream() {
        let xml = r#"<?xml version="1.0"?>
            <component type="desktop-application">
              <id>org.example.App</id>
              <name>Example &amp; Co</name>
              <name xml:lang="de">Beispiel</name>
              <developer><name>Someone Else</name></developer>
              <summary>Does things</summary>
              <url type="homepage">https://example.org</url>
              <url type="vcs-browser">https://github.com/example/app</url>
              <releases>
                <release version="2.1.0" date="2026-01-01"/>
                <release version="2.0.0" date="2025-01-01"><description><p>Old</p></description></release>
              </releases>
            </component>"#;
        let a = AppStream::parse(xml);
        assert_eq!(a.id.as_deref(), Some("org.example.App"));
        assert_eq!(a.name.as_deref(), Some("Example & Co"));
        assert_eq!(a.summary.as_deref(), Some("Does things"));
        assert_eq!(a.version.as_deref(), Some("2.1.0"));
        assert_eq!(a.url("vcs-browser").as_deref(), Some("https://github.com/example/app"));
    }

    #[test]
    fn unpacked_it_runs_by_its_apprun() {
        let dir = std::env::temp_dir().join(format!("entwine-appimage-unpack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("App-1.0-x86_64.AppImage");
        write_fake(&path, b"", &[("AppRun", b"#!/bin/sh\necho hi\n", 0o755), ("usr/bin/app", b"app", 0o755), ("app.desktop", b"[Desktop Entry]\n", 0o644)], &[("usr/bin/run", "app")]);

        let into = dir.join("unpacked");
        let seen = std::cell::Cell::new((0, 0));
        unpack(&path, &into, |done, total| seen.set((done, total))).unwrap();
        assert_eq!(std::fs::read(into.join("usr/bin/app")).unwrap(), b"app");
        let mode = std::fs::metadata(into.join(APP_RUN)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755, "it can run");
        assert_eq!(std::fs::read_link(into.join("usr/bin/run")).unwrap(), Path::new("app"), "links stay links");
        assert_eq!(seen.get(), (37, 37), "every byte of it");

        // One with nothing to run it by can't be run unpacked.
        let bare = dir.join("Bare.AppImage");
        write_fake(&bare, b"", &[("usr/bin/app", b"app", 0o755)], &[]);
        assert!(unpack(&bare, &dir.join("bare"), |_, _| {}).unwrap_err().contains("no AppRun"));
        // Nor is anything put outside where it's unpacked.
        let escaping = dir.join("Escaping.AppImage");
        write_fake(&escaping, b"", &[("AppRun", b"", 0o755)], &[("passwd", "../../../etc/passwd")]);
        assert!(unpack(&escaping, &dir.join("escaping"), |_, _| {}).unwrap_err().contains("points outside"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dwarfs_appimage_is_read_and_unpacked_as_a_squashfs_one_is() {
        let dir = std::env::temp_dir().join(format!("entwine-appimage-dwarfs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Dwarf-3.1.4-x86_64.AppImage");
        write_with_runtime(&path, b"uruntime", DWARFS_IMAGE);
        assert_eq!(image_offset(&File::open(&path).unwrap()).unwrap(), (72, Format::DwarFs));

        let meta = read_metadata(&path).unwrap();
        assert_eq!(meta.name.as_deref(), Some("Dwarf Demo"));
        assert_eq!(meta.app_id.as_deref(), Some("org.example.Dwarf"));
        assert_eq!(meta.version.as_deref(), Some("3.1.4"));
        assert_eq!(meta.summary.as_deref(), Some("Packed with DwarFS"));
        assert_eq!(meta.source_url.as_deref(), Some("https://codeberg.org/example/dwarf"));
        assert_eq!(meta.icon.map(|icon| icon.0), Some(b"\x89PNG\r\n\x1a\nnot really".to_vec()), "through .DirIcon's link");
        assert!(read_desktop_entry(&path).unwrap().contains("Name=Dwarf Demo"));

        let into = dir.join("unpacked");
        let seen = std::cell::Cell::new((0, 0));
        unpack(&path, &into, |done, total| seen.set((done, total))).unwrap();
        assert_eq!(std::fs::read(into.join("usr/bin/dwarf")).unwrap(), b"\x7fELF pretend program");
        assert!(std::fs::read_to_string(into.join(APP_RUN)).unwrap().contains("usr/bin/dwarf"));
        for program in [APP_RUN, "usr/bin/dwarf"] {
            assert_eq!(std::fs::metadata(into.join(program)).unwrap().permissions().mode() & 0o777, 0o755, "{program} can run");
        }
        assert_eq!(std::fs::read_link(into.join(".DirIcon")).unwrap(), Path::new("dwarf.png"));
        let (done, total) = seen.get();
        assert!(done == total && total > 0, "every byte of it");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_older_runtime_needs_fuse_2() {
        let dir = std::env::temp_dir().join(format!("entwine-appimage-fuse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (old, new) = (dir.join("old.AppImage"), dir.join("new.AppImage"));
        write_fake(&old, b"dlopen(): error loading libfuse.so.2", &[("AppRun", b"", 0o755)], &[]);
        write_fake(&new, b"fusermount3", &[("AppRun", b"", 0o755)], &[]);
        assert!(loads_libfuse2(&old));
        assert!(!loads_libfuse2(&new));
        assert!(!needs_missing_fuse(&new), "a newer runtime runs anywhere");
        assert_eq!(needs_missing_fuse(&old), !fuse2_here());
        assert!(!loads_libfuse2(Path::new("/nonexistent")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn update_information_can_ask_for_pre_releases() {
        let read = |info: &str| {
            let mut meta = Metadata::default();
            apply_update_info(&mut meta, info);
            meta
        };
        let latest = read("gh-releases-zsync|probono|AppImages|latest|Subsurface-*x86_64.AppImage.zsync");
        assert_eq!((latest.source_url.as_deref(), latest.pre_releases), (Some("https://github.com/probono/AppImages"), false));
        assert!(read("gh-releases-zsync|owner|app|latest-pre|App-*.AppImage.zsync").pre_releases);
        assert!(read("gh-releases-zsync|owner|app|latest-all|App-*.AppImage.zsync").pre_releases);
    }

    #[test]
    fn electrons_window_is_called_as_its_electron_names_it() {
        // Electron's own examples (spec/desktop-name-spec.ts).
        for (name, id) in [("Two Words", "two-words"), ("Version 7", "version-7"), ("@org/pkg-name", "org-pkg-name"), ("Décor Naïveté", "decor-naivete"), ("Mixed Punct / And!", "mixed-punct-and"), (" -Trim- ", "trim"), ("日本語japanese", "japanese"), ("!!!", "")] {
            assert_eq!(electron_id(name), id, "{name}");
        }
        let package = serde_json::json!({ "name": "comfyui-desktop-2", "productName": "Comfy Desktop", "version": "1.2.3" });
        let class = |package: &serde_json::Value, runtime: &str| electron_window_class(package, runtime);
        assert_eq!(class(&package, "45.3.2").as_deref(), Some("comfy-desktop"));
        assert_eq!(class(&package, "41.5.1").as_deref(), Some("comfy-desktop"), "since 41.5.1");
        assert_eq!(class(&package, "41.5.0").as_deref(), Some("Comfy Desktop"), "before, its product name");
        assert_eq!(class(&package, "33.2.0").as_deref(), Some("Comfy Desktop"));
        let named = serde_json::json!({ "name": "tool", "desktopName": "org.example.Tool.desktop" });
        assert_eq!(class(&named, "42.0.0").as_deref(), Some("org.example.Tool"), "as it says, if it says");
        assert_eq!(class(&serde_json::json!({ "name": "tool" }), "42.0.0").as_deref(), Some("tool"));
        assert_eq!(class(&serde_json::json!({ "productName": "日本語" }), "42.0.0"), None, "nothing to go by");
        assert_eq!(class(&package, "not a version"), None);
    }

    #[test]
    fn an_electron_appimage_says_what_its_window_is_called() {
        let dir = std::env::temp_dir().join(format!("entwine-appimage-electron-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // An asar archive: its index (JSON, padded to 4 bytes), then the files.
        let package = br#"{ "name": "comfyui-desktop-2", "productName": "Comfy Desktop", "version": "1.2.3" }"#;
        let index = format!(r#"{{"files":{{"main.js":{{"size":3,"offset":"0"}},"package.json":{{"size":{},"offset":"3"}}}}}}"#, package.len());
        let padded = index.len().div_ceil(4) * 4;
        let mut asar = Vec::new();
        for word in [4, padded + 8, padded + 4, index.len()] {
            asar.extend_from_slice(&(word as u32).to_le_bytes());
        }
        asar.extend_from_slice(index.as_bytes());
        asar.resize(16 + padded, 0);
        asar.extend_from_slice(b"1;\n");
        asar.extend_from_slice(package);
        // Its program, with Electron's version where one chunk read ends.
        let mut program = vec![0u8; (1 << 20) - 12 - "Chrome/156.0.8078.100 ".len()];
        program.extend_from_slice(b"Chrome/156.0.8078.100 Electron/45.3.2 Safari");
        let path = dir.join("comfy.AppImage");
        let files: &[(&str, &[u8], u16)] = &[
            ("AppRun", b"#!/bin/bash\nBIN=\"$APPDIR/comfyui-desktop-2\"\nexec \"$BIN\"\n", 0o755),
            ("comfyui-desktop-2", &program, 0o755),
            ("comfyui-desktop-2.desktop", b"[Desktop Entry]\nName=Comfy Desktop\nStartupWMClass=Comfy Desktop\nX-AppImage-Version=261201obhz5ydeo\n", 0o644),
            ("resources/app.asar", &asar, 0o644),
        ];
        write_fake(&path, b"", files, &[]);
        let meta = read_metadata(&path).unwrap();
        assert_eq!(meta.version.as_deref(), Some("1.2.3"));
        assert_eq!(meta.app_id.as_deref(), Some("comfyui-desktop-2"), "named as it was");
        assert_eq!(meta.window_class.as_deref(), Some("comfy-desktop"), "its window's real name, not its entry's");

        // Not an Electron app: nothing's known better than its own entry.
        let plain = dir.join("plain.AppImage");
        write_fake(&plain, b"", &[("AppRun", b"", 0o755), ("app.desktop", b"[Desktop Entry]\nName=App\nStartupWMClass=App\n", 0o644)], &[]);
        assert_eq!(read_metadata(&plain).unwrap().window_class, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn electrons_update_settings_say_where_its_feed_is() {
        let feed = |file: &str| match std::env::consts::ARCH {
            "aarch64" => file.replace("-linux.yml", "-linux-arm64.yml"),
            _ => file.to_string(),
        };
        let source = |yaml: &str| electron_source(yaml);
        assert_eq!(
            source("channel: latest\nprovider: generic\nurl: https://download.todesktop.com/241130tqe9q3y\nupdaterCacheDirName: comfyui-desktop-2-updater\n"),
            Some(feed("https://download.todesktop.com/241130tqe9q3y/latest-linux.yml"))
        );
        assert_eq!(source("provider: generic\nurl: 'https://example.com/app/'\nchannel: beta\n"), Some(feed("https://example.com/app/beta-linux.yml")));
        assert_eq!(source("provider: github\nowner: someone\nrepo: app\n").as_deref(), Some("https://github.com/someone/app"));
        assert_eq!(source("provider: s3\nbucket: my-app\nregion: eu-west-1\npath: /releases\n"), Some(feed("https://my-app.s3.eu-west-1.amazonaws.com/releases/latest-linux.yml")));
        assert_eq!(source("provider: s3\nbucket: my-app\n"), Some(feed("https://my-app.s3.amazonaws.com/latest-linux.yml")));
        assert_eq!(source("provider: spaces\nname: my-app\nregion: nyc3\n"), Some(feed("https://my-app.nyc3.digitaloceanspaces.com/latest-linux.yml")));
        assert_eq!(source("provider: keygen\naccount: x\n"), None, "needs signing in");
        assert_eq!(source("provider: generic\n"), None, "nowhere");
        assert_eq!(source("provider: generic\nurl: http://example.com/app\n"), None, "not over plain http");
    }

    #[test]
    fn symlinks_stay_inside() {
        assert_eq!(resolve_link(Path::new("/.DirIcon"), Path::new("app.png")), PathBuf::from("/app.png"));
        assert_eq!(resolve_link(Path::new("/a/b"), Path::new("../../../etc/passwd")), PathBuf::from("/etc/passwd"));
    }
}
