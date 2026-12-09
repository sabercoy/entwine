//! The Versions group on an app's page, and its All Versions page.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::state::{App, State, VersionLimit};
use crate::{Ctx, ops, widgets};

/// How many of the newest versions the app's page shows. The rest are on
/// its All Versions page.
const VERSIONS_SHOWN: usize = 3;

/// "Latest Version", then the versions, newest first, each with a radio
/// button to pin it and a button to remove it. With `all` false (on the
/// app's page), only the newest few and the pinned one, then a row that
/// opens the rest. (The app's page then adds its Version limit rows.)
pub(super) fn versions_group(ctx: &Ctx, app: &App, reload: &Rc<dyn Fn()>, all: bool) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Versions")
        .build();
    widgets::explain(&group, "The pinned version is the one that runs; with none pinned, the latest does.");

    // Hiding just one version would save no room: the row that opens it
    // takes as much as the version's own.
    let show_all = all || app.versions.len() <= VERSIONS_SHOWN + 1;
    let is_pinned = |v: &crate::state::Version| app.pinned_version.as_deref() == Some(v.version_name.as_str());
    let shown: Vec<_> = app
        .versions
        .iter()
        .rev()
        .enumerate()
        .filter(|(i, v)| show_all || *i < VERSIONS_SHOWN || is_pinned(v))
        .map(|(_, v)| v)
        .collect();
    let hidden = app.versions.len() - shown.len();
    let active = app.active().map(|v| v.version_name.as_str());
    let name = app.name.clone();

    // Radio buttons: check buttons that share a group, so only one is on.
    // The first one unpins.
    let latest_radio = gtk::CheckButton::builder()
        .active(app.pinned_version.is_none())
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
                let result = ops::pin(&mut ctx.store.state.borrow_mut(), &name, None);
                ctx.report(result);
                reload();
            }
        }
    ));
    group.add(&latest);

    // The last version that isn't missing can't be removed: that's removing the app.
    let only_one = app.versions.iter().filter(|v| !v.missing).count() == 1;
    for version in shown {
        let pinned = is_pinned(version);
        let added = version.added.split('T').next().unwrap_or_default();
        let file = if version.unpacked { "Unpacked AppImage".to_string() } else { version.file_name.clone() };
        let state = if active == Some(version.version_name.as_str()) { "Active · " } else { "" };
        let (missing, added, file_name) = (version.missing, added.to_string(), version.file_name.clone());
        // The room it takes is filled in once it's measured (see `show_size`).
        let subtitle = move |size: Option<&str>| match (missing, size) {
            (true, _) => format!("{state}Missing: {file_name} isn't in its folder"),
            (false, Some(size)) => format!("{state}{file} · {size} · added {added}"),
            (false, None) => format!("{state}{file} · added {added}"),
        };
        let row = adw::ActionRow::builder()
            .title(&version.version_name)
            .subtitle(subtitle(None))
            .use_markup(false)
            .build();
        if version.missing {
            row.add_css_class("warning");
        } else if let Some(folder) = ctx.store.state.borrow().version_folder(&app.name, &version.version_name) {
            show_size(&row, folder, subtitle);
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
        let (name, version_name) = (app.name.clone(), version.version_name.clone());
        radio.connect_toggled(glib::clone!(
            #[strong] ctx,
            #[strong] reload,
            move |radio| {
                if radio.is_active() {
                    let result = ops::pin(&mut ctx.store.state.borrow_mut(), &name, Some(&version_name));
                    ctx.report(result);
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
        let (name, version_name) = (app.name.clone(), version.version_name.clone());
        remove.connect_clicked(glib::clone!(
            #[strong] ctx,
            #[strong] reload,
            move |_| {
                let result = ops::remove_version(&mut ctx.store.state.borrow_mut(), &name, &version_name);
                if ctx.report(result) {
                    reload();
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
        let name = app.name.clone();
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
    let reload: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak] toolbar,
        #[strong] app_reload,
        #[to_owned] name,
        move || {
            app_reload();
            fill_versions_page(&ctx, &name, &toolbar, &app_reload);
        }
    ));
    super::add_reload_action(&page, reload.clone());
    super::take_versions(ctx, &page, &header, move || app_name.clone(), reload);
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
    let state = ctx.store.state.borrow();
    // Gone (its last version was removed): `app_reload` goes back to the library.
    let Some(app) = state.app(name) else { return };
    let page = adw::PreferencesPage::new();
    page.add(&versions_group(ctx, app, &reload, true));
    super::replace_page(toolbar, &page);
}

/// This app's own version limit (see `widgets::version_limit_rows`).
pub(super) fn version_limit_rows(ctx: &Ctx, state: &State, app: &App, refresh_updates: &Rc<dyn Fn()>) -> (adw::ComboRow, adw::SpinRow) {
    let name = app.name.clone();
    let own = app.overrides.version_limit;
    let count = app.versions.len().max(1) as u32;
    // The number before one is first chosen: the default limit, if it is
    // one, but never below what the app already has (that would be refused).
    let start = match own.unwrap_or(state.defaults.version_limit) {
        VersionLimit::Keep(n) => n.max(count),
        VersionLimit::Unlimited => count.max(3),
    };
    let default = Some(state.defaults.version_limit);
    widgets::version_limit_rows(default, own, start, glib::clone!(
        #[strong] ctx,
        #[strong] refresh_updates,
        move |wanted| {
            // Not below the number of versions it already has: the user
            // has to choose which ones to remove.
            let result = ops::set(&mut ctx.store.state.borrow_mut(), Some(&name), ops::Setting::VersionLimit(wanted));
            if !ctx.report(result) {
                return Err(ctx.store.state.borrow().app(&name).map_or(1, |app| app.versions.len() as u32));
            }
            // The limit decides whether updates have room.
            refresh_updates();
            Ok(())
        }
    ))
}

thread_local! {
    /// What each version folder takes on its drive, by folder and when it
    /// last changed: so rebuilding a page (after every change) doesn't
    /// measure them all again. (`thread_local`: GTK only runs on the main
    /// thread.)
    static SIZES: RefCell<HashMap<PathBuf, (Option<std::time::SystemTime>, u64)>> = RefCell::default();
}

/// Put what a version's `folder` takes on its drive in `row`'s subtitle
/// (made by `subtitle`), as soon as it's known: measured on a worker
/// thread the first time, as a big one (Blender's) takes a moment.
fn show_size(row: &adw::ActionRow, folder: PathBuf, subtitle: impl Fn(Option<&str>) -> String + 'static) {
    let changed = |folder: &Path| std::fs::metadata(folder).and_then(|meta| meta.modified()).ok();
    let known = SIZES.with_borrow(|sizes| sizes.get(&folder).filter(|(when, _)| *when == changed(&folder)).map(|(_, size)| *size));
    let show = move |row: &adw::ActionRow, size: u64| row.set_subtitle(&subtitle(Some(&glib::format_size(size))));
    if let Some(size) = known {
        show(row, size);
        return;
    }
    let row = row.downgrade();
    glib::spawn_future_local(async move {
        let when = changed(&folder);
        let measured = folder.clone();
        let Ok(size) = gio::spawn_blocking(move || crate::files::disk_usage(&measured)).await else { return };
        SIZES.with_borrow_mut(|sizes| sizes.insert(folder, (when, size)));
        // (Unless the page was rebuilt meanwhile: its new row asks again.)
        if let Some(row) = row.upgrade() {
            show(&row, size);
        }
    });
}
