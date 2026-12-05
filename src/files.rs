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

use crate::state::{ASSETS, AddAction};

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

/// What a cancelled copy fails with. (Check `Cancellable::is_cancelled`
/// to tell it from other failures.)
const CANCELLED: &str = "Cancelled";

/// Copy or move each item into place, reporting progress over all of them
/// (0.0 to 1.0), then make `program` executable, if given.
///
/// All or nothing: each item only appears under its own name once it's
/// complete; if one fails, or `cancel` is cancelled, those already done
/// are undone (copies removed, moves put back); and when moving to another
/// drive, the originals are only deleted once everything is in place.
/// Never replaces anything. Returns what went wrong once everything was
/// in place (an original that couldn't be removed), if anything did.
pub async fn install(
    items: &[Item],
    action: AddAction,
    program: Option<&Path>,
    progress: impl Fn(f64),
    cancel: &gio::Cancellable,
) -> Result<Vec<String>, Box<dyn Error>> {
    if let Some(taken) = items.iter().find(|item| item.to.symlink_metadata().is_ok()) {
        return Err(format!("{} already exists", taken.to.display()).into());
    }
    let total: u64 = items.iter().map(|item| tree_size(&item.from)).sum::<u64>().max(1);
    let mut finished = 0u64;
    let mut done: Vec<(&Item, Done)> = Vec::new();
    let result = async {
        for item in items {
            if cancel.is_cancelled() {
                return Err(CANCELLED.into());
            }
            if let Some(folder) = item.to.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let size = tree_size(&item.from);
            // Moving within the same drive is a rename: instant, and atomic.
            if action == AddAction::Move && std::fs::rename(&item.from, &item.to).is_ok() {
                done.push((item, Done::Renamed));
            } else {
                // Otherwise copy to a temporary name, then rename it into
                // place (atomic, since it's within the same folder).
                let mut partial = item.to.as_os_str().to_owned();
                partial.push(PARTIAL);
                let partial = PathBuf::from(partial);
                remove_any(&partial); // left over from a crash
                let base = finished;
                let copied = copy_tree(&item.from, &partial, |bytes| progress((base + bytes) as f64 / total as f64), cancel).await;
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
    let mut problems = Vec::new();
    if action == AddAction::Move {
        for (item, how) in &done {
            if let Done::Copied = how {
                let removed = match item.from.symlink_metadata() {
                    Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&item.from),
                    _ => std::fs::remove_file(&item.from),
                };
                if let Err(e) = removed {
                    problems.push(format!("Added, but couldn't remove the original {}: {e}", item.from.display()));
                }
            }
        }
    }
    Ok(problems)
}

/// How `move_folder` moved a folder.
#[derive(Debug, PartialEq, Eq)]
pub enum Moved {
    /// On the same drive: renamed, so it's only in its new place.
    Renamed,
    /// To another drive: copied, and the original is still there, for the
    /// caller to delete (`remove_folder`) once it has recorded where the
    /// copy is. Then a crash in between leaves two copies, never none.
    Copied,
}

/// Move a folder to `to`, which mustn't exist yet: renamed if it's on the
/// same drive (instant), else copied, reporting progress (0.0 to 1.0), and
/// all or nothing (see `install`).
pub async fn move_folder(from: &Path, to: &Path, progress: impl Fn(f64), cancel: &gio::Cancellable) -> Result<Moved, Box<dyn Error>> {
    if to.symlink_metadata().is_ok() {
        return Err(format!("{} already exists", to.display()).into());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::rename(from, to) {
        Ok(()) => return Ok(Moved::Renamed),
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {}
        Err(e) => return Err(e.into()),
    }
    install(&[Item { from: from.to_path_buf(), to: to.to_path_buf() }], AddAction::Copy, None, progress, cancel).await?;
    Ok(Moved::Copied)
}

/// Delete a folder and everything in it, on a worker thread (a big one
/// takes a while).
pub async fn remove_folder(path: &Path) -> io::Result<()> {
    let path = path.to_path_buf();
    gio::spawn_blocking(move || std::fs::remove_dir_all(path)).await.unwrap_or_else(|_| Err(io::Error::other("deleting failed")))
}

/// The room a file or folder takes on its drive. (Less than `tree_size`
/// for sparse files; less than both on drives that share blocks between
/// copies, but a copy to another drive can't share them.)
pub fn disk_usage(path: &Path) -> u64 {
    let Ok(meta) = path.symlink_metadata() else { return 0 };
    if !meta.is_dir() {
        return meta.blocks() * 512;
    }
    let inside: u64 = std::fs::read_dir(path).map(|entries| entries.filter_map(|e| e.ok()).map(|e| disk_usage(&e.path())).sum()).unwrap_or(0);
    meta.blocks() * 512 + inside
}

/// The room left on the drive `folder` is on, if it can be told.
pub fn free_space(folder: &Path) -> Option<u64> {
    let info = gio::File::for_path(folder).query_filesystem_info("filesystem::free", gio::Cancellable::NONE).ok()?;
    info.has_attribute("filesystem::free").then(|| info.attribute_uint64("filesystem::free"))
}

/// Whether two paths (that exist) are on the same drive.
pub fn same_drive(a: &Path, b: &Path) -> bool {
    matches!((a.metadata(), b.metadata()), (Ok(a), Ok(b)) if a.dev() == b.dev())
}

/// Whether programs can run from `folder`, found by trying: a drive
/// formatted for Windows (exFAT, NTFS), or mounted `noexec`, often can't.
/// `Err` if nothing can be written there at all.
pub fn can_run_programs(folder: &Path) -> io::Result<bool> {
    let test = folder.join(format!(".entwine-run-test-{}", std::process::id()));
    std::fs::write(&test, "#!/bin/sh\nexit 0\n")?;
    // (Run again if it's "busy": a program started elsewhere at the moment
    // it was written can briefly hold it open for writing.)
    let run = || {
        for _ in 0..20 {
            match std::process::Command::new(&test).status() {
                Err(e) if e.kind() == io::ErrorKind::ExecutableFileBusy => std::thread::sleep(std::time::Duration::from_millis(10)),
                result => return result.ok(),
            }
        }
        None
    };
    let ran = std::fs::set_permissions(&test, std::fs::Permissions::from_mode(0o755))
        .ok()
        .and_then(|()| run())
        .is_some_and(|status| status.success());
    let _ = std::fs::remove_file(&test);
    Ok(ran)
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
pub fn tree_size(path: &Path) -> u64 {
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
/// copy's blocks with the original instead of duplicating them. It
/// doesn't say how far it's got, so that's measured as it goes.
async fn copy_tree(from: &Path, to: &Path, progress: impl Fn(u64), cancel: &gio::Cancellable) -> Result<(), Box<dyn Error>> {
    let meta = from.symlink_metadata()?;
    let sparse = meta.is_file() && meta.blocks() * 512 < meta.len();
    if meta.is_file() && !sparse {
        let size = meta.len() as f64;
        copy_with_progress(from, to, |fraction| progress((fraction * size) as u64), cancel).await?;
        return Ok(());
    }
    let args: [&std::ffi::OsStr; 6] = ["cp".as_ref(), "-a".as_ref(), "--reflink=auto".as_ref(), "-T".as_ref(), from.as_os_str(), to.as_os_str()];
    let process = gio::Subprocess::newv(&args, gio::SubprocessFlags::STDERR_PIPE)?;
    let mut finished = process.communicate_utf8_future(None);
    let (_, error) = loop {
        let tick = glib::timeout_future(std::time::Duration::from_millis(250));
        match select(&mut finished, tick).await {
            Either::Left((result, _)) => break result?,
            Either::Right(_) if cancel.is_cancelled() => {
                process.force_exit();
                let _ = finished.await;
                remove_any(to);
                return Err(CANCELLED.into());
            }
            Either::Right(_) => {
                // Read on a worker thread: a big folder takes a moment.
                let copy = to.to_path_buf();
                progress(gio::spawn_blocking(move || tree_size(&copy)).await.unwrap_or(0));
            }
        }
    };
    if !process.is_successful() {
        remove_any(to);
        let error = error.map(|e| e.trim().to_string()).filter(|e| !e.is_empty());
        return Err(error.unwrap_or_else(|| format!("Couldn't copy {}", from.display())).into());
    }
    progress(tree_size(from));
    Ok(())
}

/// Copy a file, reporting progress (0.0 to 1.0) as it goes. Cancelling
/// stops it at its next progress report. (Dropping GIO's copy stops it.)
async fn copy_with_progress(source: &Path, destination: &Path, progress: impl Fn(f64), cancel: &gio::Cancellable) -> Result<(), Box<dyn Error>> {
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
            Either::Right((Some(_), _)) if cancel.is_cancelled() => return Err(CANCELLED.into()),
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

/// A file's checksum of this kind, as lowercase hex (see `checksums`).
pub async fn checksum(path: &Path, kind: glib::ChecksumType) -> io::Result<String> {
    Ok(checksums(path, &[kind], &|_| {}).await?.remove(0))
}

/// A file's checksums of these kinds, as lowercase hex, in the same order.
/// Reads the whole file once, on a worker thread so the window keeps
/// responding (a big AppImage takes seconds). `progress` hears how much
/// of it has been read (0.0 to 1.0).
pub async fn checksums(path: &Path, kinds: &[glib::ChecksumType], progress: &impl Fn(f64)) -> io::Result<Vec<String>> {
    let (path, kinds) = (path.to_path_buf(), kinds.to_vec());
    let hashing = with_progress(
        move |said| {
            let mut file = std::fs::File::open(&path)?;
            let total = file.metadata()?.len();
            let mut checksums = kinds
                .iter()
                .map(|kind| glib::Checksum::new(*kind).ok_or_else(|| io::Error::other("GLib can't work that checksum out")))
                .collect::<io::Result<Vec<_>>>()?;
            let mut buffer = vec![0; 1 << 20];
            let mut done = 0;
            loop {
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                for checksum in &mut checksums {
                    checksum.update(&buffer[..read]);
                }
                done += read as u64;
                said(done, total);
            }
            Ok(checksums.into_iter().map(|checksum| checksum.string().unwrap_or_default().to_string()).collect())
        },
        progress,
    );
    hashing.await.unwrap_or_else(|| Err(io::Error::other("hashing the file failed")))
}

/// Run `work` on a worker thread (unpacking, or hashing, say), telling
/// `progress` how far it's got (0.0 to 1.0) every quarter of a second,
/// from what `work` says as it goes (so much done, of so much). `None`:
/// it panicked.
pub async fn with_progress<T: Send + 'static>(work: impl FnOnce(&dyn Fn(u64, u64)) -> T + Send + 'static, progress: &impl Fn(f64)) -> Option<T> {
    use std::sync::atomic::{AtomicU64, Ordering};
    let done = std::sync::Arc::new(AtomicU64::new(0));
    let said = done.clone();
    let working = gio::spawn_blocking(move || {
        work(&|so_far, total| {
            let permille = so_far.saturating_mul(1000).checked_div(total).unwrap_or(1000);
            said.store(permille, Ordering::Relaxed);
        })
    });
    let mut working = std::pin::pin!(working);
    loop {
        let tick = std::pin::pin!(glib::timeout_future(std::time::Duration::from_millis(250)));
        match select(working.as_mut(), tick).await {
            Either::Left((result, _)) => return result.ok(),
            Either::Right(_) => progress(done.load(Ordering::Relaxed) as f64 / 1000.0),
        }
    }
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

/// The name (before `.png` or `.svg`) of an icon, in an `assets` folder:
/// - the app's (`<app>/assets/icon.png`): one the user chose, which covers
///   every version and update, and moves with the app's folder on a rename;
/// - a version's (`<version>/assets/icon.png`, next to its `core` folder):
///   the one it came with, kept so the library can show it without opening
///   the program again, and so it goes to the Trash along with the
///   version. It's the fallback when the user hasn't chosen one.
const ICON: &str = "icon";

/// Save the icon the user chose for an app, in its `assets` folder.
pub fn save_icon(app_folder: &Path, bytes: &[u8]) -> io::Result<()> {
    write_icon(&app_folder.join(ASSETS), bytes)
}

/// Save the icon a version came with, in its `assets` folder.
pub fn save_version_icon(version_folder: &Path, bytes: &[u8]) -> io::Result<()> {
    write_icon(&version_folder.join(ASSETS), bytes)
}

/// Write `icon.png` or `icon.svg` in `folder`, replacing either.
///
/// An image bigger than `ICON_PIXELS` is saved shrunk to that, so it's
/// quick to load: see `ICON_PIXELS` for why. (SVGs are saved as they are:
/// they're small, and sharp at any size.)
fn write_icon(folder: &Path, bytes: &[u8]) -> io::Result<()> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]);
    let ext = if head.contains("<svg") { "svg" } else { "png" };
    let shrunk = if ext == "png" { shrink_icon(bytes) } else { None };
    let bytes = shrunk.as_deref().unwrap_or(bytes);
    for old in icon_paths(folder, ICON) {
        let _ = std::fs::remove_file(old);
    }
    std::fs::create_dir_all(folder)?;
    std::fs::write(folder.join(format!("{ICON}.{ext}")), bytes)
}

fn icon_paths(folder: &Path, stem: &str) -> [PathBuf; 2] {
    [folder.join(format!("{stem}.png")), folder.join(format!("{stem}.svg"))]
}

/// An image, made ready to save as an icon (see `save_icon`): an SVG as it
/// is (it's sharp at any size), anything else GTK can read as a PNG, no
/// bigger than `ICON_PIXELS`. `None` if it isn't an image.
pub fn icon_image(bytes: &[u8]) -> Option<Vec<u8>> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_lowercase();
    // (A web page can have an SVG in it, too.)
    if head.contains("<svg") && !head.contains("<html") {
        return Some(bytes.to_vec());
    }
    let image = read_image(bytes)?;
    shrunk(&image).unwrap_or(image).save_to_bufferv("png", &[]).ok()
}

/// An image shrunk to `ICON_PIXELS` (either way, keeping its shape), as a
/// PNG. `None` if it's no bigger than that already, or isn't an image GTK
/// can read: then it's saved as it is.
fn shrink_icon(bytes: &[u8]) -> Option<Vec<u8>> {
    shrunk(&read_image(bytes)?)?.save_to_bufferv("png", &[]).ok()
}

fn read_image(bytes: &[u8]) -> Option<gdk_pixbuf::Pixbuf> {
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from(bytes));
    gdk_pixbuf::Pixbuf::from_stream(&stream, gio::Cancellable::NONE).ok()
}

/// `image` shrunk to `ICON_PIXELS`; `None` if it's no bigger than that.
fn shrunk(image: &gdk_pixbuf::Pixbuf) -> Option<gdk_pixbuf::Pixbuf> {
    let (width, height) = (image.width(), image.height());
    let max = crate::state::ICON_PIXELS as i32;
    if width.max(height) <= max {
        return None;
    }
    let scale = max as f64 / width.max(height) as f64;
    let size = |n: i32| ((n as f64 * scale).round() as i32).max(1);
    // `Hyper`: the slowest and best-looking way to shrink; it's done once.
    image.scale_simple(size(width), size(height), gdk_pixbuf::InterpType::Hyper)
}

/// The icon the user chose for an app, if there is one.
pub fn find_icon(app_folder: &Path) -> Option<PathBuf> {
    icon_paths(&app_folder.join(ASSETS), ICON).into_iter().find(|path| path.exists())
}

/// The icon a version came with, if it had one.
pub fn find_version_icon(version_folder: &Path) -> Option<PathBuf> {
    icon_paths(&version_folder.join(ASSETS), ICON).into_iter().find(|path| path.exists())
}

/// The icon file an app shows for one of its versions: a file among that
/// version's own, if its icon is one (see `App::icon_path`), else the one
/// chosen for every version, else (unless the icon theme has the one its
/// files name, which comes first: see `themed_name`) the one the version
/// came with (an AppImage's). `None`: no file, so the icon theme's, else a
/// generic one.
pub fn icon_file(state: &crate::state::State, app: &crate::state::App, version: &str) -> Option<PathBuf> {
    let own = || state.version_folder(&app.name, version).and_then(|folder| find_version_icon(&folder));
    if let Some(path) = &app.icon_path {
        return state.core_folder(&app.name, version).and_then(|core| file_within(&core, path)).or_else(own);
    }
    if let Some(chosen) = state.app_folder(&app.name).and_then(|folder| find_icon(&folder)) {
        return Some(chosen);
    }
    if !app.own_icon && themed_name(app).is_some() {
        return None;
    }
    own()
}

/// The icon its files name (see `App::icon_name`), if the icon theme in
/// use has it.
pub fn themed_name(app: &crate::state::App) -> Option<&str> {
    app.icon_name.as_deref().filter(|name| crate::icon_theme::has(name))
}

/// Whether `path` is a path within a folder, as an app's icon among its
/// files is (see `App::icon_path`): relative, and never climbing out.
pub fn is_inner_path(path: &str) -> bool {
    let path = Path::new(path);
    !path.as_os_str().is_empty() && path.components().all(|part| matches!(part, std::path::Component::Normal(_)))
}

/// The file at `path` within `root` (see `is_inner_path`), if it's there,
/// and is in it: not through a link that leads out of it.
pub fn file_within(root: &Path, path: &str) -> Option<PathBuf> {
    if !is_inner_path(path) {
        return None;
    }
    let file = root.join(path);
    let real = file.canonicalize().ok()?;
    (real.starts_with(root.canonicalize().ok()?) && real.is_file()).then_some(file)
}

/// Image files in a folder (and the folders in it), as paths within it:
/// those near its top first. Links aren't followed, and only so many are
/// listed.
pub fn image_files(root: &Path) -> Vec<String> {
    const MOST: usize = 1000;
    const DEEPEST: usize = 12;
    let mut found = Vec::new();
    let mut folders = vec![(PathBuf::new(), 0)];
    while let Some((folder, depth)) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&folder)) else { continue };
        for entry in entries.filter_map(Result::ok) {
            let Ok(kind) = entry.file_type() else { continue };
            let path = folder.join(entry.file_name());
            if kind.is_dir() && depth < DEEPEST {
                folders.push((path, depth + 1));
            } else if kind.is_file() && is_image_name(&path) {
                found.push((depth, path.to_string_lossy().into_owned()));
            }
        }
        if found.len() >= MOST {
            break;
        }
    }
    found.sort();
    found.into_iter().take(MOST).map(|(_, path)| path).collect()
}

/// Whether a file's named like an image an icon can be.
pub fn is_image_name(path: &Path) -> bool {
    let ext = path.extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "png" | "svg" | "svgz" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "xpm")
}

/// Remove the icon the user chose for an app, if there is one, and its
/// `assets` folder if that leaves it empty.
pub fn remove_icon(app_folder: &Path) -> io::Result<()> {
    let assets = app_folder.join(ASSETS);
    for path in icon_paths(&assets, ICON) {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    let _ = std::fs::remove_dir(assets);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run an install to completion on the GLib main loop.
    fn run(items: &[Item], action: AddAction, program: Option<&Path>) -> Result<(), Box<dyn Error>> {
        // A main loop of its own: tests run at the same time, on other threads.
        glib::MainContext::new().block_on(install(items, action, program, |_| {}, &gio::Cancellable::new())).map(|_| ())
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
        run(&[item(&source, &copied)], AddAction::Copy, Some(&copied)).unwrap();
        assert!(source.exists(), "copy keeps the original");
        assert_eq!(std::fs::metadata(&copied).unwrap().len(), 5_000_000);
        assert_eq!(mode(&copied), 0o755, "made executable");
        assert_eq!(std::fs::read_dir(copied.parent().unwrap()).unwrap().count(), 1, "nothing partial left");

        set_executable(&copied, false).unwrap();
        assert_eq!(mode(&copied), 0o644, "executable bits removed");

        let plain = dir.join("lib/App/versions/1.0-plain/App-1.0.AppImage");
        run(&[item(&source, &plain)], AddAction::Copy, None).unwrap();
        assert_eq!(mode(&plain), 0o644, "left as it was");

        assert!(run(&[item(&source, &copied)], AddAction::Copy, None).is_err(), "never overwrites");

        let failed = dir.join("lib/App/versions/9.9/App-9.9.AppImage");
        assert!(run(&[item(&dir.join("no-such-file"), &failed)], AddAction::Copy, None).is_err());
        assert_eq!(std::fs::read_dir(failed.parent().unwrap()).unwrap().count(), 0, "a failed copy leaves nothing behind");

        let moved = dir.join("lib/App/versions/1.0-moved/App-1.0.AppImage");
        run(&[item(&source, &moved)], AddAction::Move, None).unwrap();
        assert!(!source.exists(), "move removes the original");
        assert!(moved.exists());

        save_icon(&dir.join("lib/App"), b"<?xml version='1.0'?><svg/>").unwrap();
        assert_eq!(find_icon(&dir.join("lib/App")), Some(dir.join("lib/App/assets/icon.svg")));
        remove_icon(&dir.join("lib/App")).unwrap();
        assert_eq!(find_icon(&dir.join("lib/App")), None);
        assert!(!dir.join("lib/App/assets").exists(), "an empty assets folder goes too");
        remove_icon(&dir.join("lib/App")).unwrap(); // already gone is fine
        save_version_icon(&dir.join("lib/App/versions/1.0"), b"<svg/>").unwrap();
        assert_eq!(find_version_icon(&dir.join("lib/App/versions/1.0")), Some(dir.join("lib/App/versions/1.0/assets/icon.svg")));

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
        run(&items, AddAction::Copy, Some(&version.join("bin/tool"))).unwrap();
        assert_eq!(mode(&version.join("bin/tool")), 0o755, "permissions kept");
        assert_eq!(std::fs::read_link(version.join("lib/libtool.so.1")).unwrap(), Path::new("libtool.so"), "links kept");
        assert_eq!(std::fs::read(dir.join("lib/Tool/data/storage/db")).unwrap(), dir.join("Tool/storage/db").to_string_lossy().as_bytes());
        let copied = std::fs::metadata(dir.join("lib/Tool/data/storage/segment")).unwrap();
        assert_eq!(copied.len(), 64 << 20);
        assert!(copied.blocks() * 512 < 1 << 20, "still sparse: {} bytes on disk", copied.blocks() * 512);

        // The last item fails (its source is gone): the others are undone.
        let again = dir.join("lib/Tool/versions/2.0");
        let items = [item(&dir.join("Tool/bin"), &again.join("bin")), item(&dir.join("Tool/nothing"), &again.join("nothing"))];
        assert!(run(&items, AddAction::Copy, None).is_err());
        assert!(!again.join("bin").exists(), "a failed install takes back what it put in place");
        assert!(dir.join("Tool/bin/tool").exists(), "and never touches the originals");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn checksums_come_from_one_read() {
        let path = std::env::temp_dir().join(format!("entwine-checksums-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let heard = std::cell::Cell::new(0.0);
        let found = glib::MainContext::new().block_on(checksums(&path, &[glib::ChecksumType::Sha256, glib::ChecksumType::Sha1], &|f| heard.set(f))).unwrap();
        assert_eq!(found, ["ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", "a9993e364706816aba3e25717850c26c9cd0d89d"]);
        assert_eq!(glib::MainContext::new().block_on(checksum(&path, glib::ChecksumType::Sha1)).unwrap(), found[1]);
        assert!((0.0..=1.0).contains(&heard.get()));
        std::fs::remove_file(&path).unwrap();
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
            let image = gdk_pixbuf::Pixbuf::from_file(dir.join("assets/icon.png")).unwrap();
            (image.width(), image.height())
        };

        // Too big: shrunk to `ICON_PIXELS` the long way, keeping its shape.
        save_icon(&dir, &png(max * 4, max * 2)).unwrap();
        assert_eq!(saved_size(), (max, max / 2));
        // Small enough: saved as it is, byte for byte.
        let small = png(64, 64);
        save_icon(&dir, &small).unwrap();
        assert_eq!(std::fs::read(dir.join("assets/icon.png")).unwrap(), small);
        // SVGs are never touched.
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='9999' height='9999'/>";
        save_icon(&dir, svg).unwrap();
        assert_eq!(std::fs::read(dir.join("assets/icon.svg")).unwrap(), svg);
        assert!(!dir.join("assets/icon.png").exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn folders_move_within_and_across_drives() {
        use std::cell::Cell;
        fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
            glib::MainContext::new().block_on(future)
        }
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/entwine-move-{}", std::process::id()));
        let away = std::env::temp_dir().join(format!("entwine-move-{}", std::process::id()));
        let app = here.join("library/App");
        let write = |path: &Path, contents: &str, mode: u32| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        write(&app.join("versions/1.0/core/app"), "#!/bin/sh\n", 0o755);
        write(&app.join("data/db"), "data", 0o644);
        assert!(can_run_programs(&here).unwrap());

        // The same drive: a rename.
        let mut to = here.join("elsewhere/App");
        let moved = block_on(move_folder(&app, &to, |_| {}, &gio::Cancellable::new())).unwrap();
        assert_eq!(moved, Moved::Renamed);
        assert!(!app.exists() && to.join("data/db").exists());

        // Somewhere already taken: refused, nothing changed.
        std::fs::create_dir_all(&app).unwrap();
        assert!(block_on(move_folder(&to, &app, |_| {}, &gio::Cancellable::new())).is_err());
        assert!(to.join("data/db").exists());

        // Another drive (where `/tmp` is one): a copy, the original kept.
        if !same_drive(&here, &std::env::temp_dir()) {
            std::fs::create_dir_all(&away).unwrap();
            let copied = away.join("App");
            let last = Cell::new(0.0);
            let moved = block_on(move_folder(&to, &copied, |f| last.set(f), &gio::Cancellable::new())).unwrap();
            assert_eq!(moved, Moved::Copied);
            assert_eq!(last.get(), 1.0, "progress reaches the end");
            assert_eq!(std::fs::read_to_string(copied.join("data/db")).unwrap(), "data");
            let mode = std::fs::metadata(copied.join("versions/1.0/core/app")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755, "still a program");
            assert!(to.join("data/db").exists(), "the original stays until it's deleted");
            block_on(remove_folder(&to)).unwrap();
            assert!(!to.exists());

            // Cancelled: nothing at the destination, nothing half-copied.
            let cancel = gio::Cancellable::new();
            cancel.cancel();
            to = here.join("back/App");
            assert!(block_on(move_folder(&copied, &to, |_| {}, &cancel)).is_err());
            assert!(!to.exists() && std::fs::read_dir(here.join("back")).unwrap().next().is_none());
            assert!(copied.join("data/db").exists(), "and the original is untouched");
            std::fs::remove_dir_all(&away).unwrap();
        }
        // (Tiny files can take no room of their own: btrfs keeps them with
        // its own records. A megabyte can't.)
        std::fs::write(here.join("big"), vec![1u8; 1 << 20]).unwrap();
        assert!(disk_usage(&here) >= 1 << 20);
        assert!(free_space(&here).is_some_and(|free| free > 0));
        std::fs::remove_dir_all(&here).unwrap();
    }
}
