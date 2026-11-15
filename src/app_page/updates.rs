//! The Updates group on an app's page: Auto update, and checking for and
//! installing the latest release (see `releases` for the GitHub side).

use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::widgets::override_row;
use crate::releases::{self, Found, Release};
use crate::state::{Executable, Outcome, State, UpdateStrategy};
use crate::{Ctx, ops};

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
            let result = ops::set(&mut ctx.state.borrow_mut(), Some(&name), ops::Setting::AutoUpdate(value));
            ctx.report(result)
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
        (_, None) => match exe.last_checked.as_deref().and_then(|when| when.split('T').next()) {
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
    if !matches!(ctx.state.borrow().app(name).map(releases::Source::of), Some(Ok(_))) {
        return;
    }
    set_update_state(ctx, name, UpdateState::Checking);
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        #[to_owned] name,
        async move {
            let update = match ops::check_update(&ctx.store(), &name).await {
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
            match ops::install_update(&ctx.store(), &name, &release, status).await {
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
