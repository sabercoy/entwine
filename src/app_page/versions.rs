//! The Versions group on an app's page, and its All Versions page.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::state::{Executable, State, VersionLimit};
use crate::{Ctx, files, widgets};

/// How many of the newest versions the app's page shows. The rest are on
/// its All Versions page.
const VERSIONS_SHOWN: usize = 3;

/// "Latest Version", then the versions, newest first, each with a radio
/// button to pin it and a button to remove it. With `all` false (on the
/// app's page), only the newest few and the pinned one, then a row that
/// opens the rest. (The app's page then adds its Version limit rows.)
pub(super) fn versions_group(ctx: &Ctx, exe: &Executable, reload: &Rc<dyn Fn()>, all: bool) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Versions")
        .description("The pinned version is the one that runs; with none pinned, the latest does.")
        .build();

    // Hiding just one version would save no room: the row that opens it
    // takes as much as the version's own.
    let show_all = all || exe.versions.len() <= VERSIONS_SHOWN + 1;
    let is_pinned = |v: &crate::state::Version| exe.pinned_version.as_deref() == Some(v.version_name.as_str());
    let shown: Vec<_> = exe
        .versions
        .iter()
        .rev()
        .enumerate()
        .filter(|(i, v)| show_all || *i < VERSIONS_SHOWN || is_pinned(v))
        .map(|(_, v)| v)
        .collect();
    let hidden = exe.versions.len() - shown.len();
    let active = exe.active().map(|v| v.version_name.as_str());
    let name = exe.display_name.clone();

    // Radio buttons: check buttons that share a group, so only one is on.
    // The first one unpins.
    let latest_radio = gtk::CheckButton::builder()
        .active(exe.pinned_version.is_none())
        .valign(gtk::Align::Center)
        .build();
    let latest = adw::ActionRow::builder()
        .title("Latest Version")
        .subtitle("Run the newest version, including each update once it's installed")
        .build();
    latest.add_prefix(&latest_radio);
    latest.set_activatable_widget(Some(&latest_radio));
    latest_radio.connect_toggled(glib::clone!(
        #[strong] ctx,
        #[strong] reload,
        #[strong] name,
        move |radio| {
            if radio.is_active() {
                ctx.update(|s| s.pin_version(&name, None));
                reload();
            }
        }
    ));
    group.add(&latest);

    // The last version that isn't missing can't be removed: that's removing the app.
    let only_one = exe.versions.iter().filter(|v| !v.missing).count() == 1;
    for version in shown {
        let pinned = is_pinned(version);
        let added = version.added.split('T').next().unwrap_or_default();
        let mut subtitle = if version.missing {
            format!("Missing: {} isn't in the library folder", version.file_name)
        } else {
            format!("{} · {:.1} MB · added {added}", version.file_name, version.size as f64 / 1_048_576.0)
        };
        if active == Some(version.version_name.as_str()) {
            subtitle = format!("Active · {subtitle}");
        }
        let row = adw::ActionRow::builder()
            .title(&version.version_name)
            .subtitle(subtitle)
            .use_markup(false)
            .build();
        if version.missing {
            row.add_css_class("warning");
        }

        // A missing version can't be pinned: there's nothing to run.
        let radio = gtk::CheckButton::builder()
            .active(pinned)
            .sensitive(!version.missing || pinned)
            .valign(gtk::Align::Center)
            .tooltip_text("Pin: keep running this version when newer ones are installed")
            .build();
        radio.set_group(Some(&latest_radio));
        row.add_prefix(&radio);
        row.set_activatable_widget(Some(&radio));
        let (name, version_name) = (exe.display_name.clone(), version.version_name.clone());
        radio.connect_toggled(glib::clone!(
            #[strong] ctx,
            #[strong] reload,
            move |radio| {
                if radio.is_active() {
                    ctx.update(|s| s.pin_version(&name, Some(&version_name)));
                    reload();
                }
            }
        ));

        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .tooltip_text("Move to Trash")
            .sensitive(version.missing || !only_one)
            .build();
        if version.missing {
            remove.set_tooltip_text(Some("Remove from the library (its file is already gone)"));
        } else if only_one {
            remove.set_tooltip_text(Some("The only version can't be removed; remove the app instead"));
        } else if pinned {
            remove.set_tooltip_text(Some("Move to Trash and unpin, so the latest version runs"));
        }
        let (name, version_name) = (exe.display_name.clone(), version.version_name.clone());
        remove.connect_clicked(glib::clone!(
            #[strong] ctx,
            #[strong] reload,
            move |_| {
                let result = ctx.state.borrow_mut().remove_version(&name, &version_name);
                match result {
                    Ok(folder) => {
                        if let Err(e) = files::trash(&folder) {
                            ctx.toast(&format!("Couldn't move {} to Trash: {}", folder.display(), e.message()));
                        }
                        // That was its last version, so the app is gone too:
                        // don't leave its chosen icon behind for a future
                        // app with the same name. Its folders then go if
                        // nothing else is in them. (Its data stays: that's
                        // only ever removed along with the app, on asking.)
                        let app_folder = ctx.state.borrow().app_folder(&name);
                        if ctx.state.borrow().app(&name).is_none()
                            && let Some(app_folder) = app_folder
                        {
                            let _ = files::remove_icon(&app_folder);
                            let _ = std::fs::remove_dir(app_folder.join(crate::state::VERSIONS));
                            let _ = std::fs::remove_dir(&app_folder);
                        }
                        ctx.save();
                        reload();
                    }
                    Err(message) => ctx.toast(message),
                }
            }
        ));
        row.add_suffix(&remove);
        group.add(&row);
    }

    if hidden > 0 {
        let more = adw::ActionRow::builder()
            .title("Show All Versions")
            .subtitle(format!("{hidden} more"))
            .activatable(true)
            .build();
        more.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let name = exe.display_name.clone();
        more.connect_activated(glib::clone!(#[strong] ctx, #[strong] reload, move |_| open_versions(&ctx, &name, &reload)));
        group.add(&more);
    }
    group
}

/// Open an app's All Versions page on top of its page. `app_reload`
/// rebuilds the app's page.
fn open_versions(ctx: &Ctx, name: &str, app_reload: &Rc<dyn Fn()>) {
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    toolbar.add_top_bar(&header);
    fill_versions_page(ctx, name, &toolbar, app_reload);
    let page = adw::NavigationPage::builder().title(format!("{name} Versions")).child(&toolbar).build();
    // (No renaming from here, so the name stays the same while it's open.)
    let app_name = name.to_string();
    super::take_versions(
        ctx,
        &page,
        &header,
        move || app_name.clone(),
        Rc::new(glib::clone!(
            #[strong] ctx,
            #[weak] toolbar,
            #[strong] app_reload,
            #[to_owned] name,
            move || {
                app_reload();
                fill_versions_page(&ctx, &name, &toolbar, &app_reload);
            }
        )),
    );
    ctx.nav.push(&page);
}

/// Build (or rebuild) the All Versions page. A change there also rebuilds
/// the app's page underneath, so it's up to date on the way back.
fn fill_versions_page(ctx: &Ctx, name: &str, toolbar: &adw::ToolbarView, app_reload: &Rc<dyn Fn()>) {
    let reload: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak] toolbar,
        #[strong] app_reload,
        #[to_owned] name,
        move || {
            app_reload();
            // Like `rebuild_later`: not from inside the page's own handlers.
            glib::idle_add_local_once(glib::clone!(
                #[strong] ctx,
                #[strong] toolbar,
                #[strong] app_reload,
                #[strong] name,
                move || fill_versions_page(&ctx, &name, &toolbar, &app_reload)
            ));
        }
    ));
    let state = ctx.state.borrow();
    // Gone (its last version was removed): `app_reload` goes back to the library.
    let Some(exe) = state.app(name) else { return };
    let page = adw::PreferencesPage::new();
    page.add(&versions_group(ctx, exe, &reload, true));
    toolbar.set_content(Some(&page));
}

/// This app's own version limit (see `widgets::version_limit_rows`).
pub(super) fn version_limit_rows(ctx: &Ctx, state: &State, exe: &Executable, refresh_updates: &Rc<dyn Fn()>) -> (adw::ComboRow, adw::SpinRow) {
    let name = exe.display_name.clone();
    let own = exe.overridable.version_limit;
    let count = exe.versions.len().max(1) as u32;
    // The number before one is first chosen: the default limit, if it is
    // one, but never below what the app already has (that would be refused).
    let start = match own.unwrap_or(state.overridable.version_limit) {
        VersionLimit::Keep(n) => n.max(count),
        VersionLimit::Unlimited => count.max(3),
    };
    let default = Some(state.overridable.version_limit);
    widgets::version_limit_rows(default, own, start, glib::clone!(
        #[strong] ctx,
        #[strong] refresh_updates,
        move |wanted| {
            // Not below the number of versions it already has: the user
            // has to choose which ones to remove.
            let problem = {
                let state = ctx.state.borrow();
                let Some(exe) = state.app(&name) else { return Ok(()) };
                state.limit_problem(exe, wanted.unwrap_or(state.overridable.version_limit)).map(|p| (p, exe.versions.len()))
            };
            if let Some((problem, count)) = problem {
                ctx.toast(&problem);
                return Err(count as u32);
            }
            ctx.update(|s| if let Some(exe) = s.app_mut(&name) { exe.overridable.version_limit = wanted });
            // The limit decides whether updates have room.
            refresh_updates();
            Ok(())
        }
    ))
}
