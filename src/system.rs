//! Entwine's place on this computer: where its own program is, paths as
//! they're shown, and desktop notifications.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gtk::prelude::*;
use gtk::{gio, glib};

/// This program: for the update timer to run (see `schedule`), and the
/// link in `~/.local/bin` to point at (see `on_path`).
pub fn this_program() -> Result<PathBuf, String> {
    let path = std::env::current_exe().map_err(|e| format!("Couldn't tell where Entwine is: {e}"))?;
    if path.exists() {
        return Ok(path);
    }
    // Replaced while running (rebuilt, or updated): Linux says so after its name.
    let replaced = PathBuf::from(path.to_string_lossy().trim_end_matches(" (deleted)"));
    if replaced.exists() { Ok(replaced) } else { Err(format!("{} isn't there any more", path.display())) }
}

/// `/home/sam/Entwine/App/1.0` -> `~/Entwine/App/1.0`.
pub fn home_relative(path: &Path) -> String {
    match path.strip_prefix(glib::home_dir()) {
        Ok(rest) => Path::new("~").join(rest).display().to_string(),
        Err(_) => path.display().to_string(),
    }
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
