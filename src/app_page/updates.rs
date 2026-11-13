//! The Updates group on an app's page: Auto update, and checking for and
//! installing the latest release (see `releases` for the GitHub side).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::widgets::override_row;
use crate::releases::{self, Found, Release};
use crate::state::{DropAction, Executable, Outcome, State, UpdateStrategy};
use crate::{Ctx, files, inspect};

/// Each app's update check or install, by app name: kept here rather than
/// on its page, so they carry on (and still show) however often the page
/// is rebuilt, or if it's closed and opened again.
#[derive(Default)]
pub struct Updates {
    states: HashMap<String, UpdateState>,
    /// Redraws the Updates group on the app's page, if it's open.
    views: HashMap<String, Rc<dyn Fn()>>,
}

#[derive(Clone)]
enum UpdateState {
    Checking,
    Found(Found),
    /// Downloading or installing, with how it's going.
    Installing(String),
    Failed(String),
}

/// Auto update, and a button that checks for the latest version, which
/// becomes "Install Latest Version" when there's a newer one. Returns the
/// group and a function that redraws it from the current state.
pub(super) fn updates_group(ctx: &Ctx, state: &State, exe: &Executable, reload: &Rc<dyn Fn()>) -> (adw::PreferencesGroup, Rc<dyn Fn()>) {
    let group = adw::PreferencesGroup::builder().title("Updates").build();
    let name = exe.display_name.clone();

    // The first choice ("Default") means "use the global setting".
    let auto = override_row(
        "Auto update",
        state.overridable.update_strategy.label(),
        UpdateStrategy::ALL.iter().map(|s| (*s, s.label().to_string())).collect(),
        exe.overridable.update_strategy,
        glib::clone!(#[strong] ctx, #[strong] name, move |value| {
            ctx.update(|s| if let Some(exe) = s.app_mut(&name) { exe.overridable.update_strategy = value });
            true
        }),
    );
    group.add(&auto);

    let latest = adw::ActionRow::builder().title("Latest Release").use_markup(false).build();
    let button = gtk::Button::builder().valign(gtk::Align::Center).build();
    latest.add_suffix(&button);
    group.add(&latest);

    let refresh: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] ctx,
        #[strong] name,
        #[weak] auto,
        #[weak] latest,
        #[weak] button,
        move || {
            let state = ctx.state.borrow();
            let Some(exe) = state.app(&name) else { return };
            let update = ctx.updates.borrow().states.get(&name).cloned();
            draw_updates(&state, exe, update, &auto, &latest, &button);
        }
    ));
    refresh();
    ctx.updates.borrow_mut().views.insert(name.clone(), refresh.clone());

    button.connect_clicked(glib::clone!(
        #[strong] ctx,
        #[strong] reload,
        move |_| {
            let update = ctx.updates.borrow().states.get(&name).cloned();
            match update {
                Some(UpdateState::Found(Found::Newer(release))) => install_update(&ctx, &name, release, &reload),
                _ => check_for_update(&ctx, &name),
            }
        }
    ));
    (group, refresh)
}

/// Show an app's update state: whether Auto update can be on, what the
/// last check found, and what the button does next.
fn draw_updates(state: &State, exe: &Executable, update: Option<UpdateState>, auto: &adw::ComboRow, latest: &adw::ActionRow, button: &gtk::Button) {
    // With the pinned version as the oldest at the version limit, a newer
    // version has no room, so there's no point updating.
    let blocked = state.update_blocked(exe);
    auto.set_sensitive(blocked.is_none());
    auto.set_subtitle(&blocked.as_ref().map(|why| format!("Unavailable: {why}")).unwrap_or_default());

    // Found earlier, but maybe installed since (e.g. by dropping its file).
    let update = match update {
        Some(UpdateState::Found(Found::Newer(release))) => Some(UpdateState::Found(releases::decide(release, exe))),
        update => update,
    };

    button.remove_css_class("suggested-action");
    button.set_label("Check for Latest Version");
    button.set_tooltip_text(None);
    button.set_sensitive(true);
    let subtitle = match (releases::Source::of(exe), update) {
        (Err(why), _) => {
            button.set_sensitive(false);
            format!("Can't check: {why}")
        }
        (_, None) => "Not checked yet".into(),
        (_, Some(UpdateState::Checking)) => {
            button.set_sensitive(false);
            "Checking…".into()
        }
        (_, Some(UpdateState::Failed(why))) => why,
        (_, Some(UpdateState::Found(Found::UpToDate(version)))) => format!("Up to date: {version} is the latest release"),
        (_, Some(UpdateState::Found(Found::Newer(release)))) => {
            button.set_label("Install Latest Version");
            button.add_css_class("suggested-action");
            match &blocked {
                Some(why) => {
                    button.set_sensitive(false);
                    button.set_tooltip_text(Some(why));
                    format!("{} is available, but can't be installed: {why}", release.version)
                }
                None => format!("{} is available", release.version),
            }
        }
        (_, Some(UpdateState::Installing(status))) => {
            button.set_label("Install Latest Version");
            button.set_sensitive(false);
            status
        }
    };
    latest.set_subtitle(&subtitle);
}

/// Record an app's update state, and redraw its page's Updates group.
fn set_update_state(ctx: &Ctx, name: &str, update: UpdateState) {
    let view = {
        let mut updates = ctx.updates.borrow_mut();
        updates.states.insert(name.to_string(), update);
        updates.views.get(name).cloned()
    };
    if let Some(view) = view {
        view();
    }
}

fn check_for_update(ctx: &Ctx, name: &str) {
    let source = match ctx.state.borrow().app(name).map(releases::Source::of) {
        Some(Ok(source)) => source,
        _ => return,
    };
    set_update_state(ctx, name, UpdateState::Checking);
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        #[to_owned] name,
        async move {
            let update = match check(&ctx, &name, &source).await {
                Ok(found) => UpdateState::Found(found),
                Err(why) => UpdateState::Failed(format!("Couldn't check: {why}")),
            };
            set_update_state(&ctx, &name, update);
        }
    ));
}

/// Get the latest release's file details from GitHub (not the file), and
/// compare them with what's installed.
async fn check(ctx: &Ctx, name: &str, source: &releases::Source) -> Result<Found, String> {
    let release = releases::latest(source).await?;
    hash_installed(ctx, name, &release).await;
    let state = ctx.state.borrow();
    let exe = state.app(name).ok_or("It's no longer in the library")?;
    Ok(releases::decide(release, exe))
}

/// Work out (and save) the SHA-256 of installed files that don't have one
/// yet, if comparing them with `release` needs it. Only ever once per
/// file: dropped files don't get one until the first check.
async fn hash_installed(ctx: &Ctx, name: &str, release: &Release) {
    let to_hash: Vec<(String, std::path::PathBuf)> = {
        let state = ctx.state.borrow();
        let Some(exe) = state.app(name).filter(|exe| releases::needs_hashing(release, exe)) else { return };
        exe.versions
            .iter()
            .filter(|v| v.sha256.is_none() && !v.missing)
            .filter_map(|v| Some((v.version_name.clone(), state.version_file(name, v)?)))
            .collect()
    };
    for (version, path) in to_hash {
        match files::sha256(&path).await {
            Ok(sha256) => ctx.update(|s| {
                if let Some(v) = s.app_mut(name).and_then(|exe| exe.versions.iter_mut().find(|v| v.version_name == version)) {
                    v.sha256 = Some(sha256);
                }
            }),
            Err(e) => eprintln!("Couldn't read {}: {e}", path.display()),
        }
    }
}

/// Download a release and add it to the library like a dropped file
/// (moved, not copied: the download is only a temporary file).
fn install_update(ctx: &Ctx, name: &str, release: Release, reload: &Rc<dyn Fn()>) {
    set_update_state(ctx, name, UpdateState::Installing("Downloading…".into()));
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        #[strong] reload,
        #[to_owned] name,
        async move {
            let status = |status: &str| set_update_state(&ctx, &name, UpdateState::Installing(status.to_string()));
            let progress = |fraction: f64| status(&format!("Downloading… {:.0}%", fraction * 100.0));
            let result = match releases::download(&release, progress).await {
                Ok(path) => {
                    let result = install_download(&ctx, &name, &release, &path, status).await;
                    let _ = std::fs::remove_file(&path); // still there if it wasn't installed
                    result
                }
                Err(why) => Err(format!("Couldn't download {}: {why}", release.version)),
            };
            match result {
                Ok(version) => {
                    set_update_state(&ctx, &name, UpdateState::Found(Found::UpToDate(version)));
                    reload();
                }
                Err(why) => set_update_state(&ctx, &name, UpdateState::Failed(why)),
            }
        }
    ));
}

/// Add a downloaded release file to the library. Returns the version name
/// it went in under.
async fn install_download(ctx: &Ctx, name: &str, release: &Release, path: &std::path::Path, status: impl Fn(&str)) -> Result<String, String> {
    status("Checking the download…");
    let sha256 = files::sha256(path).await.map_err(|e| format!("Couldn't read the download: {e}"))?;
    if release.sha256.as_ref().is_some_and(|expected| *expected != sha256) {
        return Err("The download was damaged (it doesn't match GitHub's checksum); try again".into());
    }
    let mut info = inspect::inspect(path).map_err(|e| format!("Couldn't read the download: {e}"))?;
    // Named after the release's tag (not whatever the file says), like
    // every version that came from a release.
    let version = {
        let state = ctx.state.borrow();
        releases::version_name(release, state.app(name).ok_or("It's no longer in the library")?)
    };
    info.meta.version = Some(version.clone());
    let mut plan = ctx.state.borrow().plan_update(&info, name).ok_or("The downloaded file isn't a program")?;
    // So later checks know this file without reading it again.
    plan.entry.versions[0].sha256 = Some(sha256);
    plan.entry.versions[0].asset_id = Some(release.asset_id);
    match &plan.outcome {
        Outcome::DifferentApp { .. } | Outcome::DifferentType { .. } | Outcome::BelongsTo { .. } | Outcome::NameTaken => {
            return Err("The downloaded file seems to be a different app".into());
        }
        Outcome::AppGone => return Err("It's no longer in the library".into()),
        Outcome::AlreadyKnown => return Ok(version),
        Outcome::AtLimit { .. } => {
            let state = ctx.state.borrow();
            let why = state.app(name).and_then(|exe| state.update_blocked(exe));
            return Err(why.unwrap_or_else(|| "The version limit is reached".into()));
        }
        Outcome::NewExecutable | Outcome::Active | Outcome::NotActive { .. } => {}
    }
    // Whatever went wrong was already passed to `status`; keep it.
    let last = RefCell::new(String::new());
    let items = [files::Item { from: info.path.clone(), to: plan.destination.clone() }];
    let outcome = crate::recent::install(ctx, &info, plan, &items, DropAction::Move, |s| {
        last.replace(s.to_string());
        status(s);
    })
    .await;
    match outcome {
        Some(Outcome::Active | Outcome::NotActive { .. }) => Ok(version),
        _ => Err(last.into_inner()),
    }
}
