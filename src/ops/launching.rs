//! Launching an app, as its Launch button and `entwine launch` do.

use super::*;
use crate::state::AppType;

/// What launching an app runs (see `launch::command`), and the folder
/// it's run in (see `RunIn`). `Err`: why it can't be launched.
pub fn launch_command(state: &State, app: &crate::state::App, args: &[String]) -> Result<(Vec<std::ffi::OsString>, PathBuf), String> {
    let name = &app.name;
    let version = app.active().ok_or("It has no versions")?;
    if version.missing {
        return Err("The active version's file isn't in its folder".into());
    }
    let unsafe_name = || "Its folder name isn't safe to use".to_string();
    let path = state.version_file(name, version).ok_or_else(unsafe_name)?;
    let folder = match app.run_in {
        RunIn::Home => Some(glib::home_dir()),
        RunIn::Data => state.data_folder(name),
        RunIn::Version => state.core_folder(name, &version.version_name),
    };
    let folders = crate::launch::Folders::of(state, app).ok_or_else(unsafe_name)?;
    let command = crate::launch::command(&app.launch_options, &path, args, &folders).map_err(|e| format!("Launch options: {e}"))?;
    Ok((command, folder.ok_or_else(unsafe_name)?))
}

/// Start an app on its own (see `launch_command`), the way the desktop
/// starts apps, but in its folder, and still running if Entwine quits.
/// `args` go right after its program. `quit_early` hears if it quits with an
/// error, or crashes, straight away (an AppImage that needs FUSE, or a
/// mistake in its launch options, say): if Entwine is still running then.
pub fn launch(store: &Store, name: &str, args: &[String], quit_early: impl Fn(String) + 'static) -> Result<Done, String> {
    let (command, folder, terminal, hint, made) = {
        let state = store.state.borrow();
        let app = state.app(name).ok_or_else(|| not_in_library(name))?;
        let (command, folder) = launch_command(&state, app, args)?;
        // If it quits straight away, the likeliest reason: an AppImage that
        // can't mount itself here, or, for an app that came with other
        // files, that it looks for them where it's started. (Or before
        // anything, that it's for another processor.)
        let other_processor = app.active().and_then(|version| state.version_file(name, version)).and_then(|file| crate::inspect::processor_of(&file));
        let hint = match app.active() {
            _ if let Some(warning) = crate::inspect::processor_warning(other_processor) => Some(format!(" · {warning}")),
            Some(version) if app.kind == AppType::AppImage && !version.unpacked && needs_missing_fuse(&state, name, version) => {
                Some(" · It needs FUSE 2 (libfuse.so.2) to run as an AppImage, which this computer doesn't have: turn on Unpack on its page to run it without FUSE".to_string())
            }
            Some(version) if app.run_in != RunIn::Version => state
                .core_folder(name, &version.version_name)
                .is_some_and(|core| came_with_files(&core, &version.file_name))
                .then_some(" · Try Run in: Version's folder, as it may need the files added with it".to_string()),
            _ => None,
        };
        // (`launch_command` has checked these are there.)
        let terminal = match app.open_in_terminal {
            true => Some(crate::desktop_entry::in_terminal(&state, app, &state.version_file(name, app.active().ok_or("It has no versions")?).ok_or("Its folder name isn't safe to use")?, args, &folder)?),
            false => None,
        };
        let folders = crate::launch::Folders::of(&state, app).ok_or("Its folder name isn't safe to use")?;
        let made = folders.make_data_folder(&app.launch_options).map_err(|e| format!("Couldn't make {}: {e}", folders.data.display()));
        (command, folder, terminal, hint.unwrap_or_default(), made)
    };
    // The data folder is only made when it's first needed.
    made?;
    std::fs::create_dir_all(&folder).map_err(|e| format!("Couldn't make {}: {e}", folder.display()))?;
    // In a terminal of its own, as its desktop entry starts it. (Not
    // followed once it's started: that's the terminal's.)
    if let Some(terminal) = terminal {
        terminal.launch(&[], gio::AppLaunchContext::NONE).map_err(|e| format!("Couldn't launch “{name}” in a terminal: {}", e.message()))?;
        return Ok(Done::new(format!("Launching “{name}” in a terminal…")));
    }
    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
    launcher.set_cwd(&folder);
    let command: Vec<&std::ffi::OsStr> = command.iter().map(|arg| arg.as_os_str()).collect();
    let process = launcher.spawn(&command).map_err(|e| format!("Couldn't launch “{name}”: {}", e.message()))?;
    store.running.borrow_mut().push(name.to_string());
    let started = std::time::Instant::now();
    let running = store.running.clone();
    let name = name.to_string();
    // Waiting also collects the process when it ends, so it doesn't linger
    // as a zombie while Entwine is running.
    glib::spawn_future_local(glib::clone!(
        #[to_owned] name,
        async move {
            let waited = process.wait_future().await;
            let mut running = running.borrow_mut();
            if let Some(i) = running.iter().position(|app| *app == name) {
                running.remove(i);
            }
            drop(running);
            if waited.is_err() {
                return;
            }
            let quick = started.elapsed() < std::time::Duration::from_secs(5);
            if quick && process.has_exited() && process.exit_status() != 0 {
                quit_early(format!("“{name}” quit straight away with exit code {}{hint}", process.exit_status()));
            } else if quick && process.has_signaled() {
                quit_early(format!("“{name}” crashed straight away (signal {}){hint}", process.term_sig()));
            }
        }
    ));
    Ok(Done::new(format!("Launching “{name}”…")))
}

/// Whether a version's file is an AppImage that can't run here as it is
/// (see `appimage::needs_missing_fuse`).
fn needs_missing_fuse(state: &State, name: &str, version: &state::Version) -> bool {
    state.version_file(name, version).is_some_and(|file| crate::appimage::needs_missing_fuse(&file))
}

/// Whether a version's `core` folder has more in it than its `program`
/// (a path within it): files that were added with it.
fn came_with_files(core: &Path, program: &str) -> bool {
    program.contains('/')
        || std::fs::read_dir(core).is_ok_and(|entries| entries.filter_map(Result::ok).any(|entry| entry.file_name() != program))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whether_files_came_with_it() {
        let core = std::env::temp_dir().join(format!("entwine-came-with-{}", std::process::id()));
        std::fs::create_dir_all(&core).unwrap();
        std::fs::write(core.join("app"), b"").unwrap();
        assert!(!came_with_files(&core, "app"), "just the program");
        assert!(came_with_files(&core, "bin/app"), "in a folder of its own");
        std::fs::create_dir_all(core.join("assets")).unwrap();
        assert!(came_with_files(&core, "app"));
        std::fs::remove_dir_all(&core).unwrap();
    }
}
