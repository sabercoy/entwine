//! The Updates group on an app's page: Auto update, and checking for and
//! installing the latest release (see `releases` for the other side).

use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::widgets::{self, override_row};
use crate::releases::{self, Found, Release};
use crate::state::{App, Outcome, State, AutoUpdate};
use crate::update_log::Origin;
use crate::{Ctx, ops, update_log_page};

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

/// Where new versions are published (Source and Pattern, as in the add
/// form), Auto update, and a button that checks for the latest version,
/// which becomes "Install Latest Version" when there's a newer one.
/// Returns the group and a function that redraws it from the current state.
pub(super) fn updates_group(ctx: &Ctx, state: &State, app: &App, reload: &Rc<dyn Fn()>) -> (adw::PreferencesGroup, Rc<dyn Fn()>) {
    let name = app.name.clone();
    let pattern = match (&app.asset_pattern, app.versions.last()) {
        (None, Some(newest)) if !newest.file_name.contains('/') => {
            format!(" Without one, it's the newest version's file name: {}.", releases::default_pattern(newest))
        }
        _ => String::new(),
    };
    let group = adw::PreferencesGroup::builder()
        .title("Updates")
        .build();
    widgets::explain(
        &group,
        &format!(
            "Where new versions are published: with a GitHub or Codeberg repository, an update feed (a …-linux.yml address) \
             or a zsync file (a ….zsync address), \
             the latest version can be checked for and installed. The pattern picks the release's file, with * for \
             the version.{pattern}"
        ),
    );

    // A different source (or pattern) makes an earlier check's answer stale.
    let changed: Rc<dyn Fn()> = Rc::new(glib::clone!(#[strong] ctx, #[strong] name, #[strong] reload, move || {
        ctx.updates.borrow_mut().states.remove(&name);
        reload();
    }));
    let source = super::optional_row(ctx, &name, "Source (repository, update feed or zsync file)", app.source_url.as_deref(), ops::Setting::Source, true, &changed);
    // Anything else can be saved, but can't be checked for releases.
    let checkable = |text: &str| text.is_empty() || crate::releases::source_address(text).is_some();
    widgets::mark(&source, checkable(app.source_url.as_deref().unwrap_or_default()));
    source.connect_changed(move |row| widgets::mark(row, checkable(row.text().trim())));
    group.add(&source);
    group.add(&super::optional_row(ctx, &name, "Release file pattern", app.asset_pattern.as_deref(), ops::Setting::Pattern, false, &changed));

    // Only a repository's releases can be pre-releases.
    let pre_releases = adw::SwitchRow::builder()
        .title("Include pre-releases")
        .subtitle("Betas and test builds too: for an app that only publishes those, or to try what's next")
        .active(app.pre_releases)
        .visible(app.source_url.as_deref().and_then(releases::repository).is_some())
        .build();
    pre_releases.connect_active_notify(glib::clone!(
        #[strong] ctx,
        #[strong] name,
        #[strong] changed,
        move |row| {
            let result = ops::set(&mut ctx.store.state.borrow_mut(), Some(&name), ops::Setting::PreReleases(row.is_active()));
            if ctx.report(result) {
                changed();
            }
        }
    ));
    group.add(&pre_releases);

    // The first choice ("Default") means "use the global setting".
    let auto = override_row(
        "Auto update",
        state.defaults.auto_update.label(),
        AutoUpdate::ALL.iter().map(|s| (*s, s.label().to_string())).collect(),
        app.overrides.auto_update,
        glib::clone!(#[strong] ctx, #[strong] name, move |value| {
            let result = ops::set(&mut ctx.store.state.borrow_mut(), Some(&name), ops::Setting::AutoUpdate(value));
            ctx.report(result)
        }),
    );
    group.add(&auto);

    let latest = adw::ActionRow::builder().title("Latest Release").use_markup(false).build();
    let button = gtk::Button::builder().valign(gtk::Align::Center).build();
    latest.add_suffix(&button);
    group.add(&latest);

    let log = widgets::button_row("View Update Log", Some("document-open-recent-symbolic"));
    widgets::on_activated(&log, glib::clone!(#[strong] ctx, #[strong] name, move || update_log_page::open(&ctx, Some(&name))));
    group.add(&log);

    let refresh: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] ctx,
        #[strong] name,
        #[weak] auto,
        #[weak] latest,
        #[weak] button,
        move || {
            let state = ctx.store.state.borrow();
            let Some(app) = state.app(&name) else { return };
            let update = ctx.updates.borrow().states.get(&name).cloned();
            draw_updates(&state, app, update, &auto, &latest, &button);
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
fn draw_updates(state: &State, app: &App, update: Option<UpdateState>, auto: &adw::ComboRow, latest: &adw::ActionRow, button: &gtk::Button) {
    // With the pinned version as the oldest at the version limit, a newer
    // version has no room, so there's no point updating.
    let blocked = state.update_blocked(app);
    // Nor without a source it can be checked from. Its choice is kept, for
    // when it has one.
    // (Said short here: the Latest Release row says it in full.)
    let unavailable = match releases::Source::of(app) {
        Err(releases::NO_SOURCE) => Some("must specify source".to_string()),
        Err(releases::NOT_A_SOURCE) => Some("source can't be checked".to_string()),
        Err(why) => Some(why.to_string()),
        Ok(_) => blocked.clone(),
    };
    auto.set_sensitive(unavailable.is_none());
    auto.set_subtitle(&unavailable.map(|why| format!("Unavailable: {why}")).unwrap_or_default());

    // Found earlier, but maybe installed since (e.g. by dropping its file).
    let update = match update {
        Some(UpdateState::Found(Found::Newer(release))) => Some(UpdateState::Found(releases::decide(release, app))),
        update => update,
    };

    button.remove_css_class("suggested-action");
    button.set_label("Check for Latest Version");
    button.set_tooltip_text(None);
    button.set_sensitive(true);
    let subtitle = match (releases::Source::of(app), update) {
        (Err(why), _) => {
            button.set_sensitive(false);
            format!("Can't check: {why}")
        }
        (_, None) => match app.last_checked.as_deref().and_then(|when| when.split('T').next()) {
            Some(day) => format!("Last checked {day}"),
            None => "Not checked yet".into(),
        },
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
                    format!("{} is available, but can't be installed: {why}", release.version_or("An update"))
                }
                None => format!("{} is available", release.version_or("An update")),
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
        updates.states.insert(name.to_string(), update.clone());
        updates.views.get(name).cloned()
    };
    if let Some(view) = view {
        view();
    }
    // Each of these ends an attempt, which is now in the log.
    if matches!(update, UpdateState::Found(_) | UpdateState::Failed(_)) {
        update_log_page::refresh(ctx);
    }
}

fn check_for_update(ctx: &Ctx, name: &str) {
    if !matches!(ctx.store.state.borrow().app(name).map(releases::Source::of), Some(Ok(_))) {
        return;
    }
    set_update_state(ctx, name, UpdateState::Checking);
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        #[to_owned] name,
        async move {
            let update = match ops::check_update(&ctx.store, &name, Origin::Window).await {
                Ok(found) => UpdateState::Found(found),
                Err(why) => UpdateState::Failed(format!("Couldn't check: {why}")),
            };
            set_update_state(&ctx, &name, update);
        }
    ));
}

/// Download a release and add it to the library (see `ops::install_update`).
fn install_update(ctx: &Ctx, name: &str, release: Release, reload: &Rc<dyn Fn()>) {
    set_update_state(ctx, name, UpdateState::Installing("Downloading…".into()));
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        #[strong] reload,
        #[to_owned] name,
        async move {
            let status = |status: &str| set_update_state(&ctx, &name, UpdateState::Installing(status.to_string()));
            match ops::install_update(&ctx.store, &name, &release, Origin::Window, status).await {
                Ok(updated) => {
                    if let Outcome::NotActive { active } = &updated.outcome {
                        ctx.toast(&format!("“{name}” {} was added, but {active} is still the active version", updated.version));
                    }
                    ctx.report(Ok(updated.done));
                    set_update_state(&ctx, &name, UpdateState::Found(Found::UpToDate(updated.version)));
                    reload();
                }
                Err(why) => set_update_state(&ctx, &name, UpdateState::Failed(why)),
            }
        }
    ));
}
