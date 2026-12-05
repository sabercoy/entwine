//! What `entwine show`, `entwine list` and `entwine rescan` print.

use super::*;

/// What puts the timer, or the link, in sync (see `ops::sync_preferences`).
pub(super) const SYNC: &str = "Fix it with: entwine sync (or Sync in Entwine's window)";

/// The timer that updates apps in the background, as systemd has it now:
/// whether it's working, what it runs, and how its last run went.
pub(super) fn background(state: &State) -> String {
    use crate::schedule;
    let wanted = schedule::wanted(state);
    let status = schedule::status(state);
    let mut lines = vec![format!("Updating in the background: {}", lowercase_first(&status.summary(wanted)))];
    if status.fixable(wanted) {
        lines.push(format!("  {SYNC}"));
    }
    if let Some(program) = &status.program {
        lines.push(format!("  Runs:     {}", crate::system::home_relative(program)));
    }
    if let Some((how, output)) = status.last_run() {
        lines.push(format!("  Last run: {how}"));
        lines.extend(output.iter().map(|line| format!("            {line}")));
    }
    lines.join("\n")
}

/// Add to PATH: whether `entwine` can be typed in a terminal, and if not,
/// why not.
pub(super) fn terminal(state: &State) -> String {
    let status = crate::on_path::status(state);
    let mut lines = vec![format!("  {}", status.summary(state.add_to_path))];
    if status.fixable(state.add_to_path) {
        lines.push(format!("  {SYNC}"));
    }
    lines.join("\n")
}

/// The library's settings, or (`app`) an app's details and options.
pub(super) fn show(state: &State, name: Option<&str>) -> String {
    let home = |path: &std::path::Path| crate::system::home_relative(path);
    let Some(app) = name.and_then(|name| state.app(name)) else {
        let o = &state.defaults;
        return [
            format!("Library folder:   {}", home(&o.library_location)),
            format!("Apps:             {}", state.apps.len()),
            format!("version-limit:    {}", o.version_limit.label().to_lowercase()),
            format!("auto-update:      {}", o.auto_update.label().to_lowercase()),
            format!("when-added:       {:?}", state.add_action).to_lowercase(),
            format!("make-executable:  {}", if state.make_executable { "yes" } else { "no" }),
            format!("layout:           {:?}", state.library_layout).to_lowercase(),
            format!("add-to-path:      {}", if state.add_to_path { "yes" } else { "no" }),
            terminal(state),
            background(state),
        ]
        .join("\n");
    };
    let name = &app.name;
    let own = |value: Option<String>, default: String| value.unwrap_or_else(|| format!("default ({default})"));
    let mut lines = vec![format!("{name}, {}", app.kind.in_sentence())];
    if let Some(folder) = state.app_folder(name) {
        lines.push(format!("Folder:           {}", home(&folder)));
    }
    lines.push("Versions:".into());
    let active = app.active().map(|v| v.version_name.clone());
    for v in app.versions.iter().rev() {
        let mut notes = Vec::new();
        if active.as_ref() == Some(&v.version_name) {
            notes.push("runs");
        }
        if app.pinned_version.as_ref() == Some(&v.version_name) {
            notes.push("pinned");
        }
        if v.missing {
            notes.push("missing");
        }
        if v.unpacked {
            notes.push("unpacked");
        }
        let notes = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join(", ")) };
        lines.push(format!("  {}{notes}  {}", v.version_name, v.file_name));
    }
    let o = &app.overrides;
    let g = &state.defaults;
    lines.extend([
        format!("version-limit:    {}", own(o.version_limit.map(|l| l.label().to_lowercase()), g.version_limit.label().to_lowercase())),
        format!(
            "auto-update:      {}{}",
            own(o.auto_update.map(|s| s.label().to_lowercase()), g.auto_update.label().to_lowercase()),
            match crate::releases::Source::of(app) {
                Ok(_) => String::new(),
                Err(why) => format!(" (can't update: {})", crate::ops::lower_first(why)),
            }
        ),
        format!("executable:       {}", if app.executable { "yes" } else { "no" }),
        format!("run-in:           {:?}", app.run_in).to_lowercase(),
        format!("launch-options:   {}", if app.launch_options.is_empty() { "none" } else { &app.launch_options }),
        format!("source:           {}", app.source_url.as_deref().unwrap_or("none")),
        format!("pattern:          {}", app.asset_pattern.as_deref().unwrap_or("none")),
        format!("homepage:         {}", app.homepage_url.as_deref().unwrap_or("none")),
        format!("desktop-entry:    {}", match crate::desktop_entry::status(state, app) {
            crate::desktop_entry::Status::Apps { file, changed: false } => format!("its own entry ({file})"),
            crate::desktop_entry::Status::Apps { file, changed: true } => format!("its own entry ({file}), with paths kept right by Entwine"),
            crate::desktop_entry::Status::Entwines(file) => format!("yes ({file})"),
            crate::desktop_entry::Status::None if app.desktop_entry => "yes (not made yet)".into(),
            crate::desktop_entry::Status::None => "no".into(),
        }),
        format!("terminal:         {}", if app.open_in_terminal { "yes" } else { "no" }),
        format!("keywords:         {}", if app.keywords.is_empty() { "none".into() } else { app.keywords.join(", ") }),
    ]);
    if app.kind == crate::state::AppType::AppImage {
        lines.push(format!("unpack:           {}", if app.unpack { "yes" } else { "no" }));
    }
    if app.source_url.as_deref().and_then(crate::releases::repository).is_some() {
        lines.push(format!("pre-releases:     {}", if app.pre_releases { "yes" } else { "no" }));
    }
    if let Some(app_id) = &app.app_id {
        lines.push(format!("App ID:           {app_id}"));
    }
    if let Some(class) = &app.window_class {
        lines.push(format!("Window class:     {class}"));
    }
    if let Some(url) = &app.icon_url {
        lines.push(format!("Icon from:        {url}"));
    }
    if let Some(path) = &app.icon_path {
        lines.push(format!("icon-path:        {path} (each version's own)"));
    }
    if let Some(name) = &app.icon_name {
        let used = app.versions.last().is_some_and(|newest| crate::files::icon_file(state, app, &newest.version_name).is_none());
        let note = match (used, crate::icon_theme::has(name)) {
            (true, true) => "the icon theme's, named by its files",
            (_, false) => "named by its files, but the icon theme hasn't got it",
            (false, true) if app.own_icon && app.icon_path.is_none() => "named by its files; its own is used instead (icon own)",
            (false, true) => "named by its files; the icon chosen is used instead",
        };
        lines.push(format!("Icon name:        {name} ({note})"));
    }
    if let Err(why) = ops::launch_command(state, app, &[]) {
        lines.push(format!("Can't launch:     {why}"));
    }
    if let Some(when) = &app.last_checked {
        lines.push(format!("Last checked:     {when}"));
    }
    if let Some(why) = state.update_blocked(app) {
        lines.push(format!("Can't update:     {why}"));
    }
    lines.join("\n")
}

/// "It doesn't…" → "it doesn't…", for the middle of a sentence.
pub(super) fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_lowercase().chain(chars).collect()).unwrap_or_default()
}

/// What a rescan found: each missing version, and each file that isn't in
/// the library (`adding`: which are about to be added).
pub(super) fn rescan_report(state: &State, scanned: &ops::Scanned, adding: bool) -> String {
    let mut lines = vec!["Library folder checked".to_string()];
    for (app, version) in &scanned.missing {
        lines.push(format!("Missing: {app} {version} (its file isn't in its folder)"));
    }
    for found in &scanned.unknown {
        let path = state.version_folder(&found.app, &found.version).map(|folder| folder.join(CORE).join(&found.file));
        let path = path.map_or_else(|| found.file.clone(), |path| path.display().to_string());
        lines.push(format!("Not in the library: {path}"));
    }
    if !scanned.unknown.is_empty() && !adding {
        lines.push("Add them where they are with: entwine rescan --add".into());
    }
    lines.join("\n")
}

/// One line per app: its name, the version that runs, how many it has,
/// and whether any are missing. As JSON: each app's entry in
/// `entwine.json`, with `"missing": true` on versions whose file is gone.
pub(super) fn list(state: &State, json: bool) -> String {
    if json {
        let mut apps = serde_json::to_value(&state.apps).unwrap_or_default();
        for (app, json) in state.apps.iter().zip(apps.as_array_mut().into_iter().flatten()) {
            let versions = json.get_mut("versions").and_then(|v| v.as_array_mut()).into_iter().flatten();
            for (version, entry) in app.versions.iter().zip(versions) {
                if version.missing
                    && let Some(entry) = entry.as_object_mut()
                {
                    entry.insert("missing".into(), true.into());
                }
            }
        }
        return serde_json::to_string_pretty(&apps).unwrap_or_default();
    }
    if state.apps.is_empty() {
        return "The library is empty".into();
    }
    let width = state.apps.iter().map(|app| app.name.chars().count()).max().unwrap_or(0);
    let lines: Vec<String> = state
        .apps
        .iter()
        .map(|app| {
            let mut notes = vec![app.kind.label().to_string()];
            if app.versions.len() > 1 {
                notes.push(format!("{} versions", app.versions.len()));
            }
            if app.pinned_version.is_some() {
                notes.push("pinned".into());
            }
            let unavailable = app.overrides.library_location.as_ref().is_some_and(|location| !location.is_dir());
            let missing = app.versions.iter().filter(|v| v.missing).count();
            if unavailable {
                notes.push("unavailable: its folder isn't there".into());
            } else if missing == app.versions.len() {
                notes.push("missing".into());
            } else if missing > 0 {
                notes.push(format!("{missing} missing"));
            }
            let active = app.active().map(|v| v.version_name.as_str()).unwrap_or("-");
            let pad = width - app.name.chars().count();
            format!("{}{}  {active}  ({})", app.name, " ".repeat(pad), notes.join(", "))
        })
        .collect();
    lines.join("\n")
}

/// What `entwine log` prints.
pub(super) fn update_log_text(app: Option<String>, failed: bool) -> String {
    use crate::update_log::{self, Filter, Kind};
    let filter = Filter { app, kind: failed.then_some(Kind::Failed), origin: None };
    let lines: Vec<String> = update_log::read()
        .iter()
        .filter(|entry| filter.matches(entry))
        .map(|entry| format!("{}  {}  {}  ({})", entry.when(), entry.app, entry.summary(), entry.origin.label().to_lowercase()))
        .collect();
    if lines.is_empty() { "Nothing in the update log".into() } else { lines.join("\n") }
}
