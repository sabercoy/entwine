//! Unpacking AppImages (see `App::unpack`): a version as it's added (see
//! `install`), and versions already in the library, once their app's
//! AppImages are to be unpacked.

use super::*;

/// Unpack an AppImage into a version's `core` folder (see
/// `appimage::unpack`), all or nothing: into a partial folder there first
/// (deleted by a rescan if it's left by a crash: see `scan::clean_up`),
/// then moved into place (see `files::install`), with `program` made
/// executable. `progress` hears how far it's got (0.0 to 1.0).
pub(super) async fn unpack_into(appimage: &Path, core: &Path, program: Option<&Path>, progress: &impl Fn(f64)) -> Result<Vec<String>, String> {
    let scratch = core.join(format!(".unpacking{}", files::PARTIAL));
    files::remove_any(&scratch); // left over from a crash
    // Unpacked on a worker thread, saying how far it's got as it goes.
    let done = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (from, into, written) = (appimage.to_path_buf(), scratch.clone(), done.clone());
    let unpacking = gio::spawn_blocking(move || {
        crate::appimage::unpack(&from, &into, |bytes, total| {
            let permille = bytes.saturating_mul(1000).checked_div(total).unwrap_or(1000);
            written.store(permille, std::sync::atomic::Ordering::Relaxed);
        })
    });
    let mut unpacking = std::pin::pin!(unpacking);
    let unpacked = loop {
        let tick = std::pin::pin!(glib::timeout_future(std::time::Duration::from_millis(250)));
        match futures_util::future::select(unpacking.as_mut(), tick).await {
            futures_util::future::Either::Left((result, _)) => break result.unwrap_or_else(|_| Err(format!("Couldn't unpack {}", appimage.display()))),
            futures_util::future::Either::Right(_) => progress(done.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1000.0),
        }
    };
    let placed = match unpacked {
        Ok(()) => match std::fs::read_dir(&scratch) {
            Ok(entries) => {
                let items: Vec<Item> = entries.filter_map(Result::ok).map(|entry| Item { from: entry.path(), to: core.join(entry.file_name()) }).collect();
                // (Renamed into place: it's on the same drive.)
                files::install(&items, AddAction::Move, program, |_| {}, &gio::Cancellable::new()).await.map_err(|e| format!("Couldn't put its files in place: {e}"))
            }
            Err(e) => Err(format!("Couldn't read what was unpacked: {e}")),
        },
        Err(why) => Err(why),
    };
    files::remove_any(&scratch);
    placed
}

/// Unpack an app's versions that are still AppImages, in their folders
/// (see `unpack_into`), so they run without FUSE: once Unpack is turned on
/// for it (see `Setting::Unpack`). Each is recorded as unpacked once it is,
/// and its AppImage deleted. Versions whose file is missing, or that came
/// with other files, are left as they are. `status` hears how it's going.
pub async fn unpack_versions(store: &Store, name: &str, status: impl Fn(&str)) -> Result<Done, String> {
    let _installing = Installing::start(&store.installing);
    let todo: Vec<(String, PathBuf, PathBuf, bool)> = {
        let state = store.state.borrow();
        let app = state.app(name).ok_or_else(|| not_in_library(name))?;
        if let Some(problem) = state.location_problem(name) {
            return Err(problem);
        }
        app.versions
            .iter()
            .filter(|version| !version.unpacked && !version.missing && !version.file_name.contains('/'))
            .filter_map(|version| {
                let file = state.version_file(name, version)?;
                let core = state.core_folder(name, &version.version_name)?;
                let alone = std::fs::read_dir(&core).ok()?.filter_map(Result::ok).all(|entry| entry.file_name() == version.file_name.as_str());
                let appimage = inspect::kind_of(&file).is_ok_and(|kind| kind == inspect::Kind::AppImage);
                (alone && appimage).then(|| (version.version_name.clone(), file, core, app.executable))
            })
            .collect()
    };
    let mut unpacked = Vec::new();
    let mut problems = Vec::new();
    for (version, file, core, executable) in todo {
        status(&format!("Unpacking {version}…"));
        let progress = |fraction: f64| status(&format!("Unpacking {version}… {:.0}%", fraction * 100.0));
        let program = core.join(crate::appimage::APP_RUN);
        // Its SHA-1 first, while there's an AppImage to read: a zsync file
        // tells its file by it (see `Version::sha1`).
        let sha1 = files::checksum(&file, glib::ChecksumType::Sha1).await.ok();
        if let Err(why) = unpack_into(&file, &core, executable.then_some(program.as_path()), &progress).await {
            problems.push(format!("{version}: {why}"));
            continue;
        }
        // Recorded first, then the AppImage deleted: a crash in between
        // leaves an AppImage too many, never a version that won't run.
        let recorded = {
            let mut state = store.state.borrow_mut();
            let app = state.app_mut(name);
            // Updates find their file by its name, which `AppRun` isn't.
            // (A feed or a zsync file says which file is its AppImage.)
            let from_feed = app.as_ref().and_then(|app| app.source_url.as_deref()).is_some_and(releases::names_its_file);
            let pattern = app.as_ref().and_then(|app| app.versions.last()).filter(|newest| !newest.unpacked && !from_feed).map(releases::default_pattern);
            match app.and_then(|app| {
                app.asset_pattern = app.asset_pattern.take().or(pattern);
                app.versions.iter_mut().find(|v| v.version_name == version)
            }) {
                Some(entry) => {
                    entry.file_name = crate::appimage::APP_RUN.to_string();
                    entry.unpacked = true;
                    entry.sha1 = entry.sha1.take().or(sha1);
                    true
                }
                None => false,
            }
        };
        // Removed meanwhile (with its folder): nothing to record.
        if !recorded {
            continue;
        }
        if let Err(e) = std::fs::remove_file(&file) {
            problems.push(format!("{version} is unpacked, but its AppImage couldn't be deleted: {e}"));
        }
        unpacked.push(version);
    }
    let message = match &unpacked[..] {
        [] => format!("No version of “{name}” needed unpacking"),
        [one] => format!("Unpacked {one} of “{name}”"),
        many => format!("Unpacked versions {} of “{name}”", many.join(", ")),
    };
    let done = Done { message, problems }.saved(&store.state.borrow());
    Ok(done)
}
