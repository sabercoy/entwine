//! Updating apps on a schedule, also while Entwine isn't open: a systemd
//! user timer runs `entwine update --scheduled` every hour, which updates
//! the apps that are due by their Auto update setting (see `ops::due`).
//!
//! The timer is there whenever Auto update is on (as it is by default, daily)
//! for the library or any app, and gone when it's off for all of them:
//! `sync` sets it up or takes it away, when the window opens and whenever
//! Auto update is changed. It runs whichever copy of Entwine set it up
//! last. Run while the window is open, it's carried out there (see `cli`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::state::{State, UpdateStrategy};

/// The units' name: `entwine-update.service` and `entwine-update.timer`.
const UNIT: &str = "entwine-update";

/// `~/.config/systemd/user`, where a user's own units go.
fn units_folder() -> PathBuf {
    glib::user_config_dir().join("systemd").join("user")
}

/// Whether the timer is wanted: Auto update is on for the library, or for
/// any app. (Not just for the apps there are now: one added later is
/// updated without anything else having to change.)
pub fn wanted(state: &State) -> bool {
    let on = |strategy: UpdateStrategy| strategy != UpdateStrategy::Off;
    on(state.overridable.update_strategy) || state.executables.iter().any(|exe| exe.overridable.update_strategy.is_some_and(on))
}

/// Whether the timer is set up now.
pub fn is_set_up() -> bool {
    units_folder().join(format!("{UNIT}.timer")).exists()
}

/// The service the timer starts: one run of `entwine update --scheduled`.
fn service(program: &Path) -> String {
    // Quoted for a path with spaces; `%` means something in unit files.
    let program = program.display().to_string().replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%");
    format!(
        "[Unit]\n\
         Description=Install updates of the apps in Entwine's library\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart=\"{program}\" update --scheduled\n"
    )
}

/// Every hour; a missed hour (asleep, or switched off) is caught up on
/// once the computer's back. Not all at once on the hour: GitHub sees a
/// spread of requests, not a crowd.
const TIMER: &str = "[Unit]\n\
    Description=Check for updates of the apps in Entwine's library every hour\n\
    \n\
    [Timer]\n\
    OnCalendar=hourly\n\
    RandomizedDelaySec=10min\n\
    Persistent=true\n\
    \n\
    [Install]\n\
    WantedBy=timers.target\n";

/// Set the timer up, or take it away, to match `wanted`. Does nothing
/// (and runs nothing) if it's already as wanted. Returns what changed,
/// to tell the user, if anything did.
pub fn sync(wanted: bool) -> Result<Option<String>, String> {
    // Tests change settings, but never the computer's timers.
    if cfg!(test) {
        return Ok(None);
    }
    let folder = units_folder();
    let service_file = folder.join(format!("{UNIT}.service"));
    let timer_file = folder.join(format!("{UNIT}.timer"));
    let timer = format!("{UNIT}.timer");
    if !wanted {
        if !timer_file.exists() {
            return Ok(None);
        }
        // (Not running is fine: it's being taken away.)
        let _ = systemctl(&["disable", "--now", &timer]);
        let _ = std::fs::remove_file(&timer_file);
        let _ = std::fs::remove_file(&service_file);
        systemctl(&["daemon-reload"])?;
        return Ok(Some("Apps are no longer updated in the background".into()));
    }
    let files = [(&service_file, service(&this_program()?)), (&timer_file, TIMER.to_string())];
    let changed = files.iter().any(|(path, text)| std::fs::read_to_string(path).ok().as_ref() != Some(text));
    let enabled = folder.join("timers.target.wants").join(&timer).exists();
    if !changed && enabled {
        return Ok(None);
    }
    std::fs::create_dir_all(&folder).map_err(|e| format!("Couldn't make {}: {e}", folder.display()))?;
    for (path, text) in &files {
        std::fs::write(path, text).map_err(|e| format!("Couldn't write {}: {e}", path.display()))?;
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", &timer])?;
    Ok((!enabled).then(|| "Apps are now checked for updates every hour, in the background".into()))
}

/// This program, for the timer to run.
fn this_program() -> Result<PathBuf, String> {
    let path = std::env::current_exe().map_err(|e| format!("Couldn't tell where Entwine is: {e}"))?;
    if path.exists() {
        return Ok(path);
    }
    // Replaced while running (rebuilt, or updated): Linux says so after its name.
    let replaced = PathBuf::from(path.to_string_lossy().trim_end_matches(" (deleted)"));
    if replaced.exists() { Ok(replaced) } else { Err(format!("{} isn't there any more", path.display())) }
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    let output = std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|e| format!("Couldn't run systemctl: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(format!("systemctl --user {} failed: {why}", args.join(" ")))
}

/// Show a desktop notification: for an update installed on a schedule,
/// when the window may well not be open.
pub async fn notify(summary: &str, body: &str) {
    let bus = match gio::bus_get_future(gio::BusType::Session).await {
        Ok(bus) => bus,
        Err(e) => return eprintln!("Couldn't show a notification: {e}"),
    };
    let hints: HashMap<String, glib::Variant> = HashMap::new();
    let actions: Vec<String> = Vec::new();
    // App name, replaces (none), icon, summary, body, actions, hints, timeout (the default).
    let notification = (crate::DISPLAY_NAME, 0u32, "system-software-update", summary, body, actions, hints, -1i32).to_variant();
    let sent = bus
        .call_future(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "Notify",
            Some(&notification),
            Some(glib::VariantTy::new("(u)").expect("a valid type")),
            gio::DBusCallFlags::NONE,
            5000,
        )
        .await;
    if let Err(e) = sent {
        eprintln!("Couldn't show a notification: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_runs_this_program() {
        let service = service(Path::new("/opt/My Apps/entwine"));
        assert!(service.contains("ExecStart=\"/opt/My Apps/entwine\" update --scheduled\n"), "{service}");
        assert!(super::service(Path::new("/odd/100%/entwine")).contains("/odd/100%%/entwine"));
    }

    #[test]
    fn wanted_while_any_auto_update_is_on() {
        let mut state = State::default();
        assert!(wanted(&state), "daily, by default");
        state.overridable.update_strategy = UpdateStrategy::Off;
        assert!(!wanted(&state));
        let app: crate::state::Executable =
            serde_json::from_value(serde_json::json!({ "displayName": "Foo", "type": "appImage", "overridable": { "updateStrategy": "hourly" } }))
                .unwrap();
        state.executables.push(app);
        assert!(wanted(&state));
    }
}
