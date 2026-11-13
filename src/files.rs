//! File operations: installing dropped files, permissions, the Trash, icons.

use std::error::Error;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use futures_util::future::{Either, select};
// GTK's methods live in traits, and Rust only lets you call a trait's
// methods when the trait is imported; the prelude imports them all.
use gtk::prelude::*;
use gtk::{gdk_pixbuf, gio, glib};

use crate::state::DropAction;

/// Files and folders still being copied have this added to their name, so
/// a copy cut short (e.g. by a crash) never looks finished. Distinctive,
/// since leftovers are deleted: an app's own `.part` files never are.
pub const PARTIAL: &str = ".entwine-part";

/// One thing to put in the library: a file or a folder, and where it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub from: PathBuf,
    pub to: PathBuf,
}

/// How an item got into place, to undo it if a later one fails.
enum Done {
    Renamed,
    Copied,
}

/// Copy or move each item into place, reporting progress over all of them
/// (0.0 to 1.0), then make `program` executable, if given.
///
/// All or nothing: each item only appears under its own name once it's
/// complete; if one fails, those already done are undone (copies removed,
/// moves put back); and when moving to another drive, the originals are
/// only deleted once everything is in place. Never replaces anything.
pub async fn install(items: &[Item], action: DropAction, program: Option<&Path>, progress: impl Fn(f64)) -> Result<(), Box<dyn Error>> {
    if let Some(taken) = items.iter().find(|item| item.to.symlink_metadata().is_ok()) {
        return Err(format!("{} already exists", taken.to.display()).into());
    }
    let total: u64 = items.iter().map(|item| tree_size(&item.from)).sum::<u64>().max(1);
    let mut finished = 0u64;
    let mut done: Vec<(&Item, Done)> = Vec::new();
    let result = async {
        for item in items {
            if let Some(folder) = item.to.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let size = tree_size(&item.from);
            // Moving within the same drive is a rename: instant, and atomic.
            if action == DropAction::Move && std::fs::rename(&item.from, &item.to).is_ok() {
                done.push((item, Done::Renamed));
            } else {
                // Otherwise copy to a temporary name, then rename it into
                // place (atomic, since it's within the same folder).
                let mut partial = item.to.as_os_str().to_owned();
                partial.push(PARTIAL);
                let partial = PathBuf::from(partial);
                remove_any(&partial); // left over from a crash
                let base = finished;
                let copied = copy_tree(&item.from, &partial, |bytes| progress((base + bytes) as f64 / total as f64)).await;
                // Fail rather than replace something that appeared meanwhile.
                let placed = copied.and_then(|()| {
                    if item.to.symlink_metadata().is_ok() {
                        return Err(format!("{} already exists", item.to.display()).into());
                    }
                    Ok(std::fs::rename(&partial, &item.to)?)
                });
                if let Err(e) = placed {
                    remove_any(&partial);
                    return Err(e);
                }
                done.push((item, Done::Copied));
            }
            finished += size;
            progress(finished as f64 / total as f64);
        }
        if let Some(program) = program {
            set_executable(program, true)?;
        }
        Ok::<(), Box<dyn Error>>(())
    }
    .await;

    if let Err(e) = result {
        for (item, how) in done.iter().rev() {
            match how {
                Done::Renamed => {
                    let _ = std::fs::rename(&item.to, &item.from);
                }
                Done::Copied => remove_any(&item.to),
            }
        }
        return Err(e);
    }
    // A move to another drive: everything's copied, so remove the originals.
    if action == DropAction::Move {
        for (item, how) in &done {
            if let Done::Copied = how {
                let removed = match item.from.symlink_metadata() {
                    Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&item.from),
                    _ => std::fs::remove_file(&item.from),
                };
                if let Err(e) = removed {
                    eprintln!("Installed, but couldn't remove the original {}: {e}", item.from.display());
                }
            }
        }
    }
    Ok(())
}

/// Delete a file or folder (with everything in it), if it's there.
pub fn remove_any(path: &Path) {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {}
    }
}

/// The bytes in a file, or in all the files in a folder, as they'd read
/// (for progress; a sparse file takes less room than this on disk).
fn tree_size(path: &Path) -> u64 {
    let Ok(meta) = path.symlink_metadata() else { return 0 };
    if !meta.is_dir() {
        return if meta.is_file() { meta.len() } else { 0 };
    }
    std::fs::read_dir(path).map(|entries| entries.filter_map(|e| e.ok()).map(|e| tree_size(&e.path())).sum()).unwrap_or(0)
}

/// Copy a file or a folder (with everything in it), keeping it exactly as
/// it is, and reporting how many bytes are done as it goes.
///
/// A plain file is copied with GLib, which reports progress as it goes.
/// Folders, links and sparse files go to `cp`, which keeps permissions,
/// links and times, keeps sparse files sparse (a database can be mostly
/// holes: Qdrant's 2.7 GB of files take 294 MB, and a byte-by-byte copy
/// fills them all in), and on drives that can (btrfs, XFS) shares the
/// copy's blocks with the original instead of duplicating them. Its
/// progress is only known once it's done.
async fn copy_tree(from: &Path, to: &Path, progress: impl Fn(u64)) -> Result<(), Box<dyn Error>> {
    let meta = from.symlink_metadata()?;
    let sparse = meta.is_file() && meta.blocks() * 512 < meta.len();
    if meta.is_file() && !sparse {
        let size = meta.len() as f64;
        copy_with_progress(from, to, |fraction| progress((fraction * size) as u64)).await?;
        return Ok(());
    }
    let args: [&std::ffi::OsStr; 6] = ["cp".as_ref(), "-a".as_ref(), "--reflink=auto".as_ref(), "-T".as_ref(), from.as_os_str(), to.as_os_str()];
    let process = gio::Subprocess::newv(&args, gio::SubprocessFlags::STDERR_PIPE)?;
    let (_, error) = process.communicate_utf8_future(None).await?;
    if !process.is_successful() {
        remove_any(to);
        let error = error.map(|e| e.trim().to_string()).filter(|e| !e.is_empty());
        return Err(error.unwrap_or_else(|| format!("Couldn't copy {}", from.display())).into());
    }
    progress(tree_size(from));
    Ok(())
}

/// Copy a file, reporting progress (0.0 to 1.0) as it goes.
async fn copy_with_progress(source: &Path, destination: &Path, progress: impl Fn(f64)) -> Result<(), glib::Error> {
    let (from, to) = (gio::File::for_path(source), gio::File::for_path(destination));
    // (Copying keeps the file's permissions: a program stays runnable.)
    let (mut done, mut updates) = from.copy_future(&to, gio::FileCopyFlags::NOFOLLOW_SYMLINKS, glib::Priority::DEFAULT);

    // Wait for whichever comes first, the copy finishing or a progress
    // update; on an update, report it and go back to waiting.
    loop {
        match select(done, updates.next()).await {
            Either::Left((result, _)) => {
                result?;
                break;
            }
            Either::Right((Some((current, total)), still_running)) => {
                if total > 0 {
                    progress(current as f64 / total as f64);
                }
                done = still_running;
            }
            Either::Right((None, still_running)) => {
                still_running.await?;
                break;
            }
        }
    }
    Ok(())
}

/// A file's SHA-256, as lowercase hex. Reads the whole file, on a worker
/// thread so the window keeps responding (a big AppImage takes seconds).
pub async fn sha256(path: &Path) -> io::Result<String> {
    let path = path.to_path_buf();
    let hashing = gio::spawn_blocking(move || {
        let mut file = std::fs::File::open(&path)?;
        let mut checksum = glib::Checksum::new(glib::ChecksumType::Sha256).expect("GLib always has SHA-256");
        let mut buffer = vec![0; 1 << 20];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            checksum.update(&buffer[..read]);
        }
        Ok(checksum.string().unwrap_or_default())
    });
    hashing.await.unwrap_or_else(|_| Err(io::Error::other("hashing the file failed")))
}

/// Turn a file's executable bits on (`+x` wherever it has `+r`, e.g.
/// `rw-r--r--` becomes `rwxr-xr-x`) or off.
pub fn set_executable(path: &Path, on: bool) -> io::Result<()> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    let mode = permissions.mode();
    permissions.set_mode(if on { mode | ((mode & 0o444) >> 2) } else { mode & !0o111 });
    std::fs::set_permissions(path, permissions)
}

/// Move a file or folder to the Trash. Something already gone counts as done.
pub fn trash(path: &Path) -> Result<(), glib::Error> {
    match gio::File::for_path(path).trash(gio::Cancellable::NONE) {
        Err(e) if e.matches(gio::IOErrorEnum::NotFound) => Ok(()),
        result => result,
    }
}

/// The name (before `.png` or `.svg`) of an icon the user chose for an
/// app, kept in the app's folder: it covers every version, and moves with
/// the folder on a rename.
const APP_ICON: &str = "icon";
/// The name of the icon a version came with, kept in its version folder so
/// the library can show it without opening the program again, and so it
/// goes to the Trash along with the version. Hidden, so it's never mistaken
/// for one of the version's own files (which could be called `icon.png`).
const VERSION_ICON: &str = ".icon";

/// Save the icon the user chose for an app, in its folder.
pub fn save_icon(app_folder: &Path, bytes: &[u8]) -> io::Result<()> {
    write_icon(app_folder, APP_ICON, bytes)
}

/// Save the icon a version came with, in its folder.
pub fn save_version_icon(version_folder: &Path, bytes: &[u8]) -> io::Result<()> {
    write_icon(version_folder, VERSION_ICON, bytes)
}

/// Write `<stem>.png` or `<stem>.svg` in `folder`, replacing either.
///
/// An image bigger than `ICON_PIXELS` is saved shrunk to that, so it's
/// quick to load: see `ICON_PIXELS` for why. (SVGs are saved as they are:
/// they're small, and sharp at any size.)
fn write_icon(folder: &Path, stem: &str, bytes: &[u8]) -> io::Result<()> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]);
    let ext = if head.contains("<svg") { "svg" } else { "png" };
    let shrunk = if ext == "png" { shrink_icon(bytes) } else { None };
    let bytes = shrunk.as_deref().unwrap_or(bytes);
    for old in icon_paths(folder, stem) {
        let _ = std::fs::remove_file(old);
    }
    std::fs::create_dir_all(folder)?;
    std::fs::write(folder.join(format!("{stem}.{ext}")), bytes)
}

fn icon_paths(folder: &Path, stem: &str) -> [PathBuf; 2] {
    [folder.join(format!("{stem}.png")), folder.join(format!("{stem}.svg"))]
}

/// An image shrunk to `ICON_PIXELS` (either way, keeping its shape), as a
/// PNG. `None` if it's no bigger than that already, or isn't an image GTK
/// can read: then it's saved as it is.
fn shrink_icon(bytes: &[u8]) -> Option<Vec<u8>> {
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from(bytes));
    let image = gdk_pixbuf::Pixbuf::from_stream(&stream, gio::Cancellable::NONE).ok()?;
    let (width, height) = (image.width(), image.height());
    let max = crate::state::ICON_PIXELS as i32;
    if width.max(height) <= max {
        return None;
    }
    let scale = max as f64 / width.max(height) as f64;
    let size = |n: i32| ((n as f64 * scale).round() as i32).max(1);
    // `Hyper`: the slowest and best-looking way to shrink; it's done once.
    let small = image.scale_simple(size(width), size(height), gdk_pixbuf::InterpType::Hyper)?;
    small.save_to_bufferv("png", &[]).ok()
}

/// The icon the user chose for an app, if there is one.
pub fn find_icon(app_folder: &Path) -> Option<PathBuf> {
    icon_paths(app_folder, APP_ICON).into_iter().find(|path| path.exists())
}

/// The icon a version came with, if it had one.
pub fn find_version_icon(version_folder: &Path) -> Option<PathBuf> {
    icon_paths(version_folder, VERSION_ICON).into_iter().find(|path| path.exists())
}

/// Remove the icon the user chose for an app, if there is one.
pub fn remove_icon(app_folder: &Path) -> io::Result<()> {
    for path in icon_paths(app_folder, APP_ICON) {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// The names a version's icon was saved under before it was hidden, for
/// moving an old library's icons (see `sync::migrate_layout`).
pub fn old_version_icon(version_folder: &Path) -> Option<(PathBuf, PathBuf)> {
    let old = icon_paths(version_folder, APP_ICON).into_iter().find(|path| path.exists())?;
    let ext = old.extension()?.to_string_lossy().into_owned();
    Some((old, version_folder.join(format!("{VERSION_ICON}.{ext}"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run an install to completion on the GLib main loop.
    fn run(items: &[Item], action: DropAction, program: Option<&Path>) -> Result<(), Box<dyn Error>> {
        // A main loop of its own: tests run at the same time, on other threads.
        glib::MainContext::new().block_on(install(items, action, program, |_| {}))
    }

    fn item(from: &Path, to: &Path) -> Item {
        Item { from: from.to_path_buf(), to: to.to_path_buf() }
    }

    #[test]
    fn install_copies_moves_and_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("entwine-test-{}", std::process::id()));
        let source = dir.join("App-1.0.AppImage");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&source, vec![7u8; 5_000_000]).unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let copied = dir.join("lib/App/versions/1.0/App-1.0.AppImage");
        run(&[item(&source, &copied)], DropAction::Copy, Some(&copied)).unwrap();
        assert!(source.exists(), "copy keeps the original");
        assert_eq!(std::fs::metadata(&copied).unwrap().len(), 5_000_000);
        assert_eq!(mode(&copied), 0o755, "made executable");
        assert_eq!(std::fs::read_dir(copied.parent().unwrap()).unwrap().count(), 1, "nothing partial left");

        set_executable(&copied, false).unwrap();
        assert_eq!(mode(&copied), 0o644, "executable bits removed");

        let plain = dir.join("lib/App/versions/1.0-plain/App-1.0.AppImage");
        run(&[item(&source, &plain)], DropAction::Copy, None).unwrap();
        assert_eq!(mode(&plain), 0o644, "left as it was");

        assert!(run(&[item(&source, &copied)], DropAction::Copy, None).is_err(), "never overwrites");

        let failed = dir.join("lib/App/versions/9.9/App-9.9.AppImage");
        assert!(run(&[item(&dir.join("no-such-file"), &failed)], DropAction::Copy, None).is_err());
        assert_eq!(std::fs::read_dir(failed.parent().unwrap()).unwrap().count(), 0, "a failed copy leaves nothing behind");

        let moved = dir.join("lib/App/versions/1.0-moved/App-1.0.AppImage");
        run(&[item(&source, &moved)], DropAction::Move, None).unwrap();
        assert!(!source.exists(), "move removes the original");
        assert!(moved.exists());

        save_icon(&dir.join("lib/App"), b"<?xml version='1.0'?><svg/>").unwrap();
        assert_eq!(find_icon(&dir.join("lib/App")), Some(dir.join("lib/App/icon.svg")));
        remove_icon(&dir.join("lib/App")).unwrap();
        assert_eq!(find_icon(&dir.join("lib/App")), None);
        remove_icon(&dir.join("lib/App")).unwrap(); // already gone is fine
        save_version_icon(&dir.join("lib/App/versions/1.0"), b"<svg/>").unwrap();
        assert_eq!(find_version_icon(&dir.join("lib/App/versions/1.0")), Some(dir.join("lib/App/versions/1.0/.icon.svg")));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn install_folders_and_undo_on_failure() {
        let dir = std::env::temp_dir().join(format!("entwine-tree-{}", std::process::id()));
        let write = |path: &str, mode: u32| {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, path.to_string_lossy().as_bytes()).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        write("Tool/bin/tool", 0o755);
        write("Tool/lib/libtool.so", 0o644);
        std::os::unix::fs::symlink("libtool.so", dir.join("Tool/lib/libtool.so.1")).unwrap();
        write("Tool/storage/db", 0o600);
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

        // A sparse file (a database's, say): mostly holes, which stay holes.
        let sparse = std::fs::File::create(dir.join("Tool/storage/segment")).unwrap();
        sparse.set_len(64 << 20).unwrap();

        // A folder version, its program inside, and data alongside.
        let version = dir.join("lib/Tool/versions/1.0");
        let items = [
            item(&dir.join("Tool/bin"), &version.join("bin")),
            item(&dir.join("Tool/lib"), &version.join("lib")),
            item(&dir.join("Tool/storage"), &dir.join("lib/Tool/data/storage")),
        ];
        run(&items, DropAction::Copy, Some(&version.join("bin/tool"))).unwrap();
        assert_eq!(mode(&version.join("bin/tool")), 0o755, "permissions kept");
        assert_eq!(std::fs::read_link(version.join("lib/libtool.so.1")).unwrap(), Path::new("libtool.so"), "links kept");
        assert_eq!(std::fs::read(dir.join("lib/Tool/data/storage/db")).unwrap(), dir.join("Tool/storage/db").to_string_lossy().as_bytes());
        let copied = std::fs::metadata(dir.join("lib/Tool/data/storage/segment")).unwrap();
        assert_eq!(copied.len(), 64 << 20);
        assert!(copied.blocks() * 512 < 1 << 20, "still sparse: {} bytes on disk", copied.blocks() * 512);

        // The last item fails (its source is gone): the others are undone.
        let again = dir.join("lib/Tool/versions/2.0");
        let items = [item(&dir.join("Tool/bin"), &again.join("bin")), item(&dir.join("Tool/nothing"), &again.join("nothing"))];
        assert!(run(&items, DropAction::Copy, None).is_err());
        assert!(!again.join("bin").exists(), "a failed install takes back what it put in place");
        assert!(dir.join("Tool/bin/tool").exists(), "and never touches the originals");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn big_icons_are_saved_shrunk() {
        let dir = std::env::temp_dir().join(format!("entwine-icons-{}", std::process::id()));
        let max = crate::state::ICON_PIXELS as i32;
        let png = |width, height| {
            let image = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, true, 8, width, height).unwrap();
            image.save_to_bufferv("png", &[]).unwrap()
        };
        let saved_size = || {
            let image = gdk_pixbuf::Pixbuf::from_file(dir.join("icon.png")).unwrap();
            (image.width(), image.height())
        };

        // Too big: shrunk to `ICON_PIXELS` the long way, keeping its shape.
        save_icon(&dir, &png(max * 4, max * 2)).unwrap();
        assert_eq!(saved_size(), (max, max / 2));
        // Small enough: saved as it is, byte for byte.
        let small = png(64, 64);
        save_icon(&dir, &small).unwrap();
        assert_eq!(std::fs::read(dir.join("icon.png")).unwrap(), small);
        // SVGs are never touched.
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='9999' height='9999'/>";
        save_icon(&dir, svg).unwrap();
        assert_eq!(std::fs::read(dir.join("icon.svg")).unwrap(), svg);
        assert!(!dir.join("icon.png").exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
