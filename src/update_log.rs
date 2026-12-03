//! The update log: every attempt to check for or install an update, from
//! the background run, the window or the command line, with how it went.
//! Kept beside the library, in `update-log.jsonl` (one entry per line), so
//! a damaged log can't affect the library. Failing to write it never stops
//! an update.
//!
//! An attempt that ends the same way as the app's last one, from the same
//! place, adds to that entry instead of making a new one: hourly checks
//! would otherwise bury everything else.

use std::io::Write;
use std::path::PathBuf;

use gtk::glib;
use serde::{Deserialize, Serialize};

use crate::state;

/// How many entries are kept, and for how long.
const MAX_ENTRIES: usize = 5000;
const MAX_AGE_DAYS: u64 = 90;

/// Where an attempt was made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Origin {
    Background,
    Window,
    CommandLine,
}

impl Origin {
    pub const ALL: [Origin; 3] = [Origin::Background, Origin::Window, Origin::CommandLine];

    pub fn label(self) -> &'static str {
        match self {
            Origin::Background => "Background",
            Origin::Window => "Window",
            Origin::CommandLine => "Command line",
        }
    }
}

/// How an attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Installed,
    /// A check found a newer version (and didn't go on to install it).
    Found,
    UpToDate,
    Skipped,
    Failed,
    /// The app replaced its own file with another version (see
    /// `ops::check_changes`): not an attempt of Entwine's, but its update.
    UpdatedItself,
}

impl Kind {
    pub const ALL: [Kind; 6] = [Kind::Installed, Kind::Found, Kind::UpToDate, Kind::Skipped, Kind::Failed, Kind::UpdatedItself];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Installed => "Installed",
            Kind::Found => "Update found",
            Kind::UpToDate => "Up to date",
            Kind::Skipped => "Skipped",
            Kind::Failed => "Failed",
            Kind::UpdatedItself => "Updated itself",
        }
    }
}

/// The step a failed attempt got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    Check,
    Download,
    Checksum,
    Install,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// When this first happened, and most recently (see `count`).
    pub first: String,
    pub last: String,
    /// How many attempts in a row ended this way.
    pub count: u32,
    pub app: String,
    pub origin: Origin,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<Stage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The version that was running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The version this was about: the latest release, or what went in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// The release's file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// The release's page on its repository's site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    /// Installed, but this version still runs (it's pinned, or newer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_active: Option<String>,
    /// Versions moved to the Trash to keep to the version limit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trashed: Vec<String>,
}

impl Entry {
    pub fn new(app: &str, origin: Origin, kind: Kind) -> Entry {
        let now = state::timestamp_now();
        Entry {
            first: now.clone(),
            last: now,
            count: 1,
            app: app.to_string(),
            origin,
            kind,
            stage: None,
            reason: None,
            from: None,
            to: None,
            file: None,
            size: None,
            release_url: None,
            still_active: None,
            trashed: Vec::new(),
        }
    }

    /// Whether this ended the same way as `other`, so they're one entry.
    /// (Never for an update: each one is an event of its own.)
    fn repeats(&self, other: &Entry) -> bool {
        !matches!(self.kind, Kind::Installed | Kind::UpdatedItself)
            && self.kind == other.kind
            && self.stage == other.stage
            && self.reason == other.reason
            && self.to == other.to
            && self.file == other.file
    }

    /// What happened, in a line.
    pub fn summary(&self) -> String {
        let to = self.to.as_deref();
        let reason = self.reason.as_deref().unwrap_or("no reason was given");
        match self.kind {
            Kind::Installed => {
                let mut text = format!("Installed {}", to.unwrap_or("a new version"));
                if let Some(from) = &self.from {
                    text += &format!(" (was {from})");
                }
                if let Some(active) = &self.still_active {
                    text += &format!("; {active} still runs");
                }
                if !self.trashed.is_empty() {
                    text += &format!("; moved {} to the Trash", self.trashed.join(", "));
                }
                text
            }
            Kind::UpdatedItself => {
                let mut text = format!("Updated itself to {}", to.unwrap_or("another version"));
                if let Some(from) = &self.from {
                    text += &format!(" (was {from})");
                }
                if let Some(reason) = &self.reason {
                    text += &format!("; {reason}");
                }
                text
            }
            Kind::Found => format!("{} is available", to.unwrap_or("A newer version")),
            Kind::UpToDate => format!("Up to date: {} is the latest release", to.unwrap_or("this")),
            Kind::Skipped => match to {
                Some(to) => format!("Skipped {to}: {reason}"),
                None => format!("Skipped: {reason}"),
            },
            Kind::Failed => {
                let what = match self.stage {
                    Some(Stage::Check) | None => "Couldn't check",
                    Some(Stage::Download) => "Couldn't download",
                    Some(Stage::Checksum) => "Couldn't verify the download",
                    Some(Stage::Install) => "Couldn't install",
                };
                match to {
                    Some(to) => format!("{what} {to}: {reason}"),
                    None => format!("{what}: {reason}"),
                }
            }
        }
    }

    /// When, and how often if it's repeated.
    pub fn when(&self) -> String {
        match self.count {
            1 => shown_time(&self.last),
            count => format!("{}, {count} times since {}", shown_time(&self.last), shown_time(&self.first)),
        }
    }

    /// The release's file and size, if this was about one.
    pub fn file_details(&self) -> Option<String> {
        let file = self.file.as_ref()?;
        Some(match self.size.filter(|size| *size > 0) {
            Some(size) => format!("{file} ({})", glib::format_size(size)),
            None => file.clone(),
        })
    }
}

/// Which entries to show: anything left `None` isn't filtered on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub app: Option<String>,
    pub kind: Option<Kind>,
    pub origin: Option<Origin>,
}

impl Filter {
    pub fn matches(&self, entry: &Entry) -> bool {
        self.app.as_ref().is_none_or(|app| app.eq_ignore_ascii_case(&entry.app))
            && self.kind.is_none_or(|kind| kind == entry.kind)
            && self.origin.is_none_or(|origin| origin == entry.origin)
    }
}

fn file_path() -> PathBuf {
    state::file_path().with_file_name("update-log.jsonl")
}

fn shown_time(timestamp: &str) -> String {
    let time = glib::DateTime::from_iso8601(timestamp, None).and_then(|time| time.to_local());
    time.and_then(|time| time.format("%Y-%m-%d %H:%M")).map_or_else(|_| timestamp.to_string(), String::from)
}

/// Every entry, oldest first. Lines that can't be read are left out.
pub fn read() -> Vec<Entry> {
    let text = std::fs::read_to_string(file_path()).unwrap_or_default();
    text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
}

/// Add an attempt to the log. If it can't be saved, that's only mentioned:
/// the update it's about matters more.
pub fn record(entry: Entry) {
    let mut entries = read();
    add(&mut entries, entry);
    if let Err(e) = write(&entries) {
        eprintln!("Couldn't save the update log: {e}");
    }
}

/// Whether the app's latest attempt from `origin` is a failure seen for
/// the first time (or with a new reason).
pub fn is_new_failure(app: &str, origin: Origin) -> bool {
    read().iter().rev().find(|entry| entry.app == app && entry.origin == origin).is_some_and(|entry| entry.kind == Kind::Failed && entry.count == 1)
}

fn add(entries: &mut Vec<Entry>, mut entry: Entry) {
    let latest = entries.iter().rposition(|old| old.app == entry.app && old.origin == entry.origin);
    if let Some(i) = latest.filter(|i| entry.repeats(&entries[*i])) {
        let old = entries.remove(i);
        entry.first = old.first;
        entry.count = old.count.saturating_add(1);
    }
    entries.push(entry);
    let max_age = std::time::Duration::from_secs(MAX_AGE_DAYS * 24 * 60 * 60);
    entries.retain(|entry| state::time_since(&entry.last).is_none_or(|age| age <= max_age));
    let extra = entries.len().saturating_sub(MAX_ENTRIES);
    entries.drain(..extra);
}

/// Replace the file in one step, so a crash can't leave half of it.
fn write(entries: &[Entry]) -> std::io::Result<()> {
    let path = file_path();
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let tmp = path.with_extension("jsonl.tmp");
    let mut file = std::fs::File::create(&tmp)?;
    for entry in entries {
        writeln!(file, "{}", serde_json::to_string(entry)?)?;
    }
    file.sync_all()?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(app: &str, why: &str) -> Entry {
        Entry { stage: Some(Stage::Download), reason: Some(why.into()), to: Some("2.0".into()), ..Entry::new(app, Origin::Background, Kind::Failed) }
    }

    fn clean() {
        let _ = std::fs::remove_file(file_path());
    }

    #[test]
    fn repeats_become_one_entry_until_something_changes() {
        let mut entries = Vec::new();
        add(&mut entries, failed("Foo", "no network"));
        add(&mut entries, failed("Bar", "no network"));
        add(&mut entries, failed("Foo", "no network"));
        assert_eq!(entries.len(), 2, "another app in between doesn't matter");
        assert_eq!((entries[1].app.as_str(), entries[1].count), ("Foo", 2), "and it's the latest again");

        add(&mut entries, failed("Foo", "disk full"));
        assert_eq!((entries.len(), entries[2].count), (3, 1), "a new reason is a new entry");

        let by_hand = Entry { origin: Origin::Window, ..failed("Foo", "disk full") };
        add(&mut entries, by_hand);
        assert_eq!(entries.len(), 4, "from elsewhere: its own entry");

        let installed = || Entry { to: Some("2.0".into()), ..Entry::new("Foo", Origin::Window, Kind::Installed) };
        add(&mut entries, installed());
        add(&mut entries, installed());
        assert_eq!(entries.len(), 6, "every install counts");
    }

    #[test]
    fn old_entries_and_extra_ones_go() {
        let mut entries = vec![Entry { last: "2020-01-01T00:00:00+00:00".into(), ..failed("Old", "x") }];
        add(&mut entries, failed("New", "x"));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].app, "New");

        let mut entries: Vec<Entry> = (0..MAX_ENTRIES).map(|i| failed(&format!("App{i}"), "x")).collect();
        add(&mut entries, failed("Last", "x"));
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert_eq!(entries[0].app, "App1");
        assert_eq!(entries[MAX_ENTRIES - 1].app, "Last");
    }

    #[test]
    fn it_is_saved_and_a_bad_line_is_only_skipped() {
        clean();
        record(failed("Foo", "no network"));
        assert!(is_new_failure("Foo", Origin::Background));
        record(failed("Foo", "no network"));
        assert!(!is_new_failure("Foo", Origin::Background), "not news the second time");
        record(failed("Foo", "disk full"));
        assert!(is_new_failure("Foo", Origin::Background), "a different reason is");

        let text = std::fs::read_to_string(file_path()).unwrap();
        std::fs::write(file_path(), format!("not json\n{text}")).unwrap();
        assert_eq!(read().len(), 2);
        clean();
    }

    #[test]
    fn it_says_what_happened_and_filters() {
        let entry = Entry {
            from: Some("1.0".into()),
            to: Some("2.0".into()),
            still_active: Some("1.0".into()),
            trashed: vec!["0.9".into()],
            ..Entry::new("Foo", Origin::CommandLine, Kind::Installed)
        };
        assert_eq!(entry.summary(), "Installed 2.0 (was 1.0); 1.0 still runs; moved 0.9 to the Trash");
        assert_eq!(failed("Foo", "no network").summary(), "Couldn't download 2.0: no network");

        assert!(Filter::default().matches(&entry));
        assert!(Filter { app: Some("foo".into()), kind: Some(Kind::Installed), origin: Some(Origin::CommandLine) }.matches(&entry));
        assert!(!Filter { kind: Some(Kind::Failed), ..Filter::default() }.matches(&entry));
        assert!(!Filter { origin: Some(Origin::Window), ..Filter::default() }.matches(&entry));
        assert!(!Filter { app: Some("Bar".into()), ..Filter::default() }.matches(&entry));
    }
}
