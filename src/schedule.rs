//! Updating apps on a schedule, also while Entwine isn't open: a systemd
//! user timer runs `entwine update --scheduled` every hour, which updates
//! the apps that are due by their Auto update setting (see `ops::due`).
//!
//! The timer is wanted whenever Auto update is on (as it is by default,
//! daily) for the library or any app, and not when it's off for all of
//! them. `sync` sets it up or takes it away: whenever Auto update is
//! changed, and when the user asks (Sync, or `entwine sync`: see
//! `ops::sync_preferences`), which also starts it again if it's been stopped or
//! disabled. Opening the window only looks. It runs whichever copy of
//! Entwine set it up last. Run while the window is open, it's carried out there (see
//! `cli`). `status` asks systemd how it is, and how its last run went.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::state::{State, AutoUpdate};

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
    let on = |auto: AutoUpdate| auto != AutoUpdate::Off;
    on(state.defaults.auto_update) || state.apps.iter().any(|app| app.overrides.auto_update.is_some_and(on))
}

/// The program a service file runs: its `ExecStart`, as `service` writes it.
fn program_in(service: &str) -> Option<PathBuf> {
    let quoted = service.lines().find_map(|line| line.strip_prefix("ExecStart=\""))?;
    let mut program = String::new();
    let mut chars = quoted.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(PathBuf::from(program.replace("%%", "%"))),
            '\\' => program.push(chars.next()?),
            c => program.push(c),
        }
    }
    None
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

/// The timer as it is now: Entwine's files, and what systemd says of it
/// and of its last run. Asked afresh each time (see `status`).
pub struct Status {
    /// Its files are in `units_folder`.
    pub set_up: bool,
    /// The program it runs, from its service file.
    pub program: Option<PathBuf>,
    /// What systemd says, or why it couldn't be asked.
    pub systemd: Result<Systemd, String>,
}

#[derive(Default)]
pub struct Systemd {
    /// systemd has read its files.
    pub loaded: bool,
    /// It starts with each login (`systemctl --user enable`).
    pub enabled: bool,
    /// It's counting down to its next run (`systemctl --user start`).
    pub running: bool,
    pub next: Option<glib::DateTime>,
    pub last: Option<LastRun>,
}

pub struct LastRun {
    pub started: glib::DateTime,
    pub outcome: Outcome,
    /// What it printed: what it installed, and what went wrong. (Empty if
    /// it had nothing to do, or if the journal doesn't have it any more.)
    pub output: Vec<String>,
}

pub enum Outcome {
    Running,
    Succeeded,
    Failed(String),
    /// From before systemd last started (at login, say): only when is known.
    Unknown,
}

/// Ask systemd how the timer is now.
pub fn status() -> Status {
    let folder = units_folder();
    let service_file = std::fs::read_to_string(folder.join(format!("{UNIT}.service"))).ok();
    Status {
        set_up: folder.join(format!("{UNIT}.timer")).exists(),
        program: service_file.as_deref().and_then(program_in),
        systemd: ask_systemd(),
    }
}

fn ask_systemd() -> Result<Systemd, String> {
    let timer = show(&format!("{UNIT}.timer"), "LoadState,UnitFileState,ActiveState,NextElapseUSecRealtime,LastTriggerUSec")?;
    if timer.get("LoadState").map(String::as_str) != Some("loaded") {
        return Ok(Systemd::default());
    }
    let service = show(&format!("{UNIT}.service"), "ActiveState,Result,ExecMainStatus,ExecMainStartTimestamp,InvocationID")?;
    let get = |map: &HashMap<String, String>, key: &str| map.get(key).cloned().unwrap_or_default();
    // The service knows how its last run went, until systemd restarts; the
    // timer (Persistent) remembers when it last ran even then.
    let last = match unix_time(&get(&service, "ExecMainStartTimestamp")) {
        Some(started) => {
            let outcome = match (get(&service, "ActiveState").as_str(), get(&service, "Result").as_str()) {
                ("activating", _) => Outcome::Running,
                (_, "success") => Outcome::Succeeded,
                (_, "exit-code") => Outcome::Failed(match get(&service, "ExecMainStatus").parse::<u32>() {
                    // (Entwine's own way of saying so.)
                    Ok(1) => "had problems".into(),
                    // systemd's: the program isn't there, or can't be run.
                    Ok(200..=243) => "couldn't start Entwine".into(),
                    Ok(status) => format!("ended with exit status {status}"),
                    Err(_) => "failed".into(),
                }),
                (_, "signal" | "core-dump") => Outcome::Failed("was stopped part way".into()),
                (_, "timeout") => Outcome::Failed("took too long".into()),
                (_, other) => Outcome::Failed(format!("failed ({other})")),
            };
            Some(LastRun { started, outcome, output: journal(&get(&service, "InvocationID")) })
        }
        None => unix_time(&get(&timer, "LastTriggerUSec")).map(|started| LastRun { started, outcome: Outcome::Unknown, output: Vec::new() }),
    };
    Ok(Systemd {
        loaded: true,
        enabled: get(&timer, "UnitFileState") == "enabled",
        running: get(&timer, "ActiveState") == "active",
        next: unix_time(&get(&timer, "NextElapseUSecRealtime")),
        last,
    })
}

/// `systemctl --user show`: a unit's properties, as `Key=value` lines.
fn show(unit: &str, properties: &str) -> Result<HashMap<String, String>, String> {
    let text = systemctl_output(&["show", "--timestamp=unix", "-p", properties, unit]).map_err(|why| format!("couldn't ask systemd: {why}"))?;
    Ok(text.lines().filter_map(|line| line.split_once('=')).map(|(key, value)| (key.to_string(), value.to_string())).collect())
}

/// A time as `systemctl show --timestamp=unix` gives it: `@1794681685`.
fn unix_time(value: &str) -> Option<glib::DateTime> {
    let seconds: i64 = value.strip_prefix('@')?.parse().ok()?;
    glib::DateTime::from_unix_local(seconds).ok()
}

/// What a run printed, from the journal. (The last lines, if it was a lot.)
fn journal(invocation: &str) -> Vec<String> {
    if invocation.is_empty() {
        return Vec::new();
    }
    let field = format!("_SYSTEMD_INVOCATION_ID={invocation}");
    let Ok(output) = std::process::Command::new("journalctl").args(["--user", "--quiet", "--no-pager", "-o", "cat", "-n", "10", &field]).output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout).lines().filter(|line| !line.trim().is_empty()).map(String::from).collect()
}

/// A time to show: just the time if it's today.
pub fn when(time: &glib::DateTime) -> String {
    let today = glib::DateTime::now_local().ok().map(|now| now.ymd());
    let format = if today == Some(time.ymd()) { "%H:%M" } else { "%Y-%m-%d %H:%M" };
    time.format(format).map(String::from).unwrap_or_default()
}

impl Status {
    /// What's wrong with it, if anything, given whether it's `wanted`.
    pub fn problem(&self, wanted: bool) -> Option<String> {
        if !wanted {
            return self.set_up.then(|| "it's still set up, though Auto update is off for every app".into());
        }
        if !self.set_up {
            return Some("it isn't set up".into());
        }
        let systemd = match &self.systemd {
            Ok(systemd) => systemd,
            Err(why) => return Some(why.clone()),
        };
        if !systemd.loaded {
            Some("systemd hasn't loaded it".into())
        } else if !systemd.enabled {
            Some("it's disabled in systemd, so it won't start when you log in".into())
        } else if !systemd.running {
            Some("it's stopped in systemd".into())
        } else {
            let gone = self.program.as_ref().filter(|program| !program.exists());
            gone.map(|program| format!("it runs {}, which isn't there any more", program.display()))
        }
    }

    /// Whether `sync` can put the `problem` right: not if systemd can't
    /// be asked.
    pub fn fixable(&self, wanted: bool) -> bool {
        self.problem(wanted).is_some() && self.systemd.is_ok()
    }

    /// Whether it's on, and if it's working: one line.
    pub fn summary(&self, wanted: bool) -> String {
        // (A new library's: not something gone wrong.)
        if wanted && !self.set_up {
            return "Not set up yet".into();
        }
        if let Some(problem) = self.problem(wanted) {
            return format!("Not working: {problem}");
        }
        if !wanted {
            return "Off, as Auto update is off for every app".into();
        }
        let next = self.systemd.as_ref().ok().and_then(|systemd| systemd.next.as_ref());
        match next {
            Some(next) => format!("On, every hour; next check at about {}", when(next)),
            None => "On, every hour".into(),
        }
    }

    /// How its last run went (if it's run, and systemd knows), then what
    /// it printed.
    pub fn last_run(&self) -> Option<(String, &[String])> {
        let last = self.systemd.as_ref().ok()?.last.as_ref()?;
        let at = when(&last.started);
        let how = match &last.outcome {
            Outcome::Running => format!("{at}, still running"),
            Outcome::Succeeded if last.output.is_empty() => format!("{at}, nothing to install"),
            Outcome::Succeeded | Outcome::Unknown => at,
            Outcome::Failed(why) => format!("{at}, {why}"),
        };
        Some((how, &last.output))
    }
}

/// Set the timer up, or take it away, to match `wanted`, and make sure
/// systemd has it running (it may have been stopped or disabled outside
/// Entwine). Does nothing (and changes nothing) if it's already as wanted.
/// Returns what changed, to tell the user, if anything did; it's an error
/// if it still isn't right after.
pub fn sync(wanted: bool) -> Result<Option<String>, String> {
    // Tests change settings, but never the computer's timers.
    if cfg!(test) {
        return Ok(None);
    }
    let folder = units_folder();
    let service_file = folder.join(format!("{UNIT}.service"));
    let timer_file = folder.join(format!("{UNIT}.timer"));
    let timer = format!("{UNIT}.timer");
    let before = status();
    if !wanted {
        if !before.set_up && !before.systemd.as_ref().is_ok_and(|systemd| systemd.loaded) {
            return Ok(None);
        }
        // (Not running, or not enabled, is fine: it's being taken away.)
        let _ = systemctl(&["disable", "--now", &timer]);
        let _ = systemctl(&["stop", &timer]);
        let _ = std::fs::remove_file(&timer_file);
        let _ = std::fs::remove_file(&service_file);
        systemctl(&["daemon-reload"])?;
        return Ok(Some("Apps are no longer updated in the background".into()));
    }
    let files = [(&service_file, service(&this_program()?)), (&timer_file, TIMER.to_string())];
    let changed = files.iter().any(|(path, text)| std::fs::read_to_string(path).ok().as_ref() != Some(text));
    let problem = before.problem(true);
    if !changed && problem.is_none() {
        return Ok(None);
    }
    std::fs::create_dir_all(&folder).map_err(|e| format!("Couldn't make {}: {e}", folder.display()))?;
    for (path, text) in &files {
        std::fs::write(path, text).map_err(|e| format!("Couldn't write {}: {e}", path.display()))?;
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", &timer])?;
    // Not taken on trust: asked again.
    if let Some(still) = status().problem(true) {
        return Err(format!("Updating in the background still isn't working after setting it up: {still}"));
    }
    Ok(match problem {
        _ if !before.set_up => Some("Apps are now checked for updates every hour, in the background".into()),
        // (A new program to run, but otherwise working: nothing to tell.)
        Some(_) => Some("Updating in the background is working again".into()),
        None => None,
    })
}

/// This program, for the timer to run (and the link in `~/.local/bin` to
/// point at: see `on_path`).
pub fn this_program() -> Result<PathBuf, String> {
    let path = std::env::current_exe().map_err(|e| format!("Couldn't tell where Entwine is: {e}"))?;
    if path.exists() {
        return Ok(path);
    }
    // Replaced while running (rebuilt, or updated): Linux says so after its name.
    let replaced = PathBuf::from(path.to_string_lossy().trim_end_matches(" (deleted)"));
    if replaced.exists() { Ok(replaced) } else { Err(format!("{} isn't there any more", path.display())) }
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    systemctl_output(args).map(|_| ()).map_err(|why| format!("systemctl --user {} failed: {why}", args.join(" ")))
}

/// What `systemctl --user` prints, or why it failed.
fn systemctl_output(args: &[&str]) -> Result<String, String> {
    let output = std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|e| format!("couldn't run systemctl ({e})"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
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
    fn the_program_is_read_back_from_the_service() {
        for path in ["/opt/My Apps/entwine", "/odd/100%/en\\twine", "/q/\"quoted\"/entwine"] {
            assert_eq!(program_in(&service(Path::new(path))), Some(PathBuf::from(path)), "{path}");
        }
        assert_eq!(program_in("[Service]\nExecStart=entwine\n"), None);
    }

    fn running(program: &str) -> Status {
        let systemd = Systemd { loaded: true, enabled: true, running: true, ..Systemd::default() };
        Status { set_up: true, program: Some(PathBuf::from(program)), systemd: Ok(systemd) }
    }

    #[test]
    fn what_is_wrong_with_the_timer() {
        let this = std::env::current_exe().unwrap();
        let fine = running(this.to_str().unwrap());
        assert_eq!(fine.problem(true), None);
        assert_eq!(fine.summary(true), "On, every hour");
        assert!(fine.problem(false).unwrap().contains("still set up"));

        let gone = running("/nowhere/entwine");
        assert!(gone.problem(true).unwrap().contains("/nowhere/entwine"));
        let mut stopped = running(this.to_str().unwrap());
        stopped.systemd.as_mut().unwrap().running = false;
        assert_eq!(stopped.summary(true), "Not working: it's stopped in systemd");
        stopped.systemd = Err("Couldn't run systemctl: not found".into());
        assert!(stopped.summary(true).contains("Couldn't run systemctl"));

        let off = Status { set_up: false, program: None, systemd: Ok(Systemd::default()) };
        assert_eq!(off.problem(false), None);
        assert_eq!(off.summary(true), "Not set up yet");
        assert!(off.summary(false).starts_with("Off"));
    }

    #[test]
    fn how_the_last_run_went() {
        let time = glib::DateTime::from_unix_local(1_794_681_685).unwrap();
        let mut status = running("/x");
        let last = |outcome, output: &[&str]| LastRun { started: time.clone(), outcome, output: output.iter().map(|s| s.to_string()).collect() };
        status.systemd.as_mut().unwrap().last = Some(last(Outcome::Succeeded, &[]));
        assert!(status.last_run().unwrap().0.ends_with(", nothing to install"));
        status.systemd.as_mut().unwrap().last = Some(last(Outcome::Failed("had problems".into()), &["jq: no network"]));
        let (how, output) = status.last_run().unwrap();
        assert!(how.ends_with(", had problems"), "{how}");
        assert_eq!(output, ["jq: no network"]);
    }

    #[test]
    fn wanted_while_any_auto_update_is_on() {
        let mut state = State::default();
        assert!(wanted(&state), "daily, by default");
        state.defaults.auto_update = AutoUpdate::Off;
        assert!(!wanted(&state));
        let app: crate::state::App =
            serde_json::from_value(serde_json::json!({ "name": "Foo", "type": "appImage", "overrides": { "autoUpdate": "hourly" } }))
                .unwrap();
        state.apps.push(app);
        assert!(wanted(&state));
    }
}
