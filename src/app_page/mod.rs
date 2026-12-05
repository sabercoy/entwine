//! An app's own page: its icon, name and Launch button, its versions,
//! updates and options. Opened from the Library.

mod updates;
mod versions;

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::library::{app_icon, grid_icon_size, summary};
use crate::state::{App, AppType, Outcome, RunIn, State, Target};
use std::path::PathBuf;

use crate::widgets::{self, IconRow, IconSetting, choose_icon_image};
use crate::add::recent;
use crate::{Ctx, files, ops, system};

pub use updates::Updates;
use updates::updates_group;
use versions::{version_limit_rows, versions_group};

/// Open an app's page on top of the main view (with a back button).
pub fn open_app(ctx: &Ctx, name: &str) {
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    toolbar.add_top_bar(&header);
    fill_app_page(ctx, name, &toolbar);
    let page = adw::NavigationPage::builder().title(name).child(&toolbar).build();
    // The page's title is the app's name, kept up to date on a rename.
    let reload: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak] page,
        #[weak] toolbar,
        move || rebuild_later(&ctx, &page.title(), &toolbar)
    ));
    add_reload_action(&page, reload.clone());
    take_versions(ctx, &page, &header, glib::clone!(#[weak] page, #[upgrade_or_default] move || page.title().to_string()), reload);
    ctx.nav.push(&page);
}

/// Give a page a `page.reload` action, so `refresh_open` can rebuild it.
fn add_reload_action(page: &adw::NavigationPage, reload: Rc<dyn Fn()>) {
    let action = gio::SimpleAction::new("reload", None);
    action.connect_activate(move |_, _| reload());
    let group = gio::SimpleActionGroup::new();
    group.add_action(&action);
    page.insert_action_group("page", Some(&group));
}

/// Show changes made to the library some other way than in the window
/// (on the command line): rebuild the open app pages, and the library.
/// `renamed`: an app that was renamed (from, to), so its page follows it.
pub fn refresh_open(ctx: &Ctx, renamed: Option<(&str, &str)>) {
    let pages = || -> Vec<adw::NavigationPage> {
        let stack = ctx.nav.navigation_stack();
        stack.iter::<adw::NavigationPage>().filter_map(Result::ok).filter(|page| page.tag().as_deref() != Some("main")).collect()
    };
    // An app's page is titled with its name; its All Versions page (on
    // top of it, if open) is closed, as it can't be renamed.
    if let Some((old, new)) = renamed
        && let Some(page) = pages().into_iter().find(|page| page.title() == old)
    {
        page.set_title(new);
        ctx.nav.pop_to_page(&page);
    }
    for page in pages() {
        let _ = page.activate_action("page.reload", None);
    }
    ctx.library.refresh(ctx);
}

/// Files added on an app's page (or its All Versions page) are new
/// versions of it: chosen with the header bar's "+" (or Ctrl+O), or
/// dropped onto the page. `name` says what the app is called at the time
/// (it can be renamed while its page is open); `reload` shows the new
/// version on the page once it's added.
fn take_versions(
    ctx: &Ctx,
    page: &adw::NavigationPage,
    header: &adw::HeaderBar,
    name: impl Fn() -> String + 'static,
    reload: Rc<dyn Fn()>,
) {
    let add_versions = Rc::new(glib::clone!(
        #[strong] ctx,
        move |files: Vec<gio::File>| {
            let on_done: recent::OnDone = Rc::new(glib::clone!(
                #[strong] ctx,
                #[strong] reload,
                move |outcome, status| {
                    // Other outcomes have had a toast of their own already.
                    if matches!(outcome, None | Some(Outcome::NewApp | Outcome::Active)) {
                        ctx.toast(status);
                    }
                    reload();
                }
            ));
            recent::add_files(&ctx, &files, Target::VersionOf(name()), Some(on_done));
        }
    ));

    let add = widgets::add_button("Add Version…");
    add.connect_clicked(glib::clone!(
        #[strong] ctx,
        #[strong] add_versions,
        move |_| {
            glib::spawn_future_local(glib::clone!(
                #[strong] ctx,
                #[strong] add_versions,
                async move {
                    let files = recent::choose_files(&ctx, "Add Version").await;
                    if !files.is_empty() {
                        add_versions(files);
                    }
                }
            ));
        }
    ));
    header.pack_start(&add);

    let drop_target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    drop_target.connect_drop(move |_, value, _, _| {
        let Ok(files) = value.get::<gdk::FileList>() else { return false };
        add_versions(files.files());
        true
    });
    page.add_controller(drop_target);
}

/// Rebuild an app's page (showing it under `name`, in case it was just
/// renamed) and the library list. Waits until GTK is idle, so it never
/// rebuilds the page from inside one of the page's own handlers.
fn rebuild_later(ctx: &Ctx, name: &str, toolbar: &adw::ToolbarView) {
    glib::idle_add_local_once(glib::clone!(
        #[strong] ctx,
        #[strong] toolbar,
        #[to_owned] name,
        move || {
            // Removing its last (missing) version removes the app: go back
            // to the library, from its page or its All Versions page.
            if ctx.store.state.borrow().app(&name).is_none() {
                ctx.nav.pop_to_tag("main");
                ctx.library.refresh(&ctx);
                return;
            }
            // The page is the toolbar's parent; `and_downcast` turns the
            // general "widget" GTK returns into the specific type.
            if let Some(page) = toolbar.parent().and_downcast::<adw::NavigationPage>() {
                page.set_title(&name);
            }
            fill_app_page(&ctx, &name, &toolbar);
            ctx.library.refresh(&ctx);
        }
    ));
}

/// Build (or rebuild) the contents of an app's page.
fn fill_app_page(ctx: &Ctx, name: &str, toolbar: &adw::ToolbarView) {
    // Called after every change, to show it.
    let reload: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak] toolbar,
        #[to_owned] name,
        move || rebuild_later(&ctx, &name, &toolbar)
    ));

    let state = ctx.store.state.borrow();
    let Some(app) = state.app(name) else { return };
    let page = adw::PreferencesPage::new();

    // Big icon and name at the top.
    let hero = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
    hero.append(&app_icon(&state, app, grid_icon_size(&state)));
    hero.append(&gtk::Label::builder().label(name).css_classes(["title-1"]).wrap(true).build());
    hero.append(&gtk::Label::builder().label(summary(app)).css_classes(["dim-label"]).wrap(true).build());
    // Its active version is for another processor: it likely won't run.
    let processor = app.active().and_then(|version| state.version_file(name, version)).and_then(|file| crate::inspect::processor_of(&file));
    if let Some(warning) = crate::inspect::processor_warning(processor) {
        hero.append(&crate::add::form::processor_warning_label(&warning));
    }
    // Not for Entwine itself: it's what's running, and a second one only
    // hands over to it (it's a single instance). Hidden, not disabled, as
    // it never applies here.
    if crate::system::own_app(&state).is_none_or(|own| own.name != app.name) {
        hero.append(&launch_button(ctx, &state, app));
    }
    let hero_group = adw::PreferencesGroup::new();
    hero_group.add(&hero);
    page.add(&hero_group);
    page.add(&general_group(ctx, app, toolbar, &reload));

    // Each override of a Preferences setting is in the group of the same
    // name there: Version limit in Versions, Auto update in Updates.
    let (updates, refresh_updates) = updates_group(ctx, &state, app, &reload);
    let versions = versions_group(ctx, app, &reload, false);
    let (limit, keep) = version_limit_rows(ctx, &state, app, &refresh_updates);
    versions.add(&limit);
    versions.add(&keep);
    page.add(&versions);
    page.add(&updates);
    page.add(&folder_group(ctx, name));
    page.add(&remove_group(ctx, name));
    replace_page(toolbar, &page);
}

/// The first row in `widget` with this title.
fn row_titled(widget: &gtk::Widget, title: &str) -> Option<adw::PreferencesRow> {
    if let Some(row) = widget.downcast_ref::<adw::PreferencesRow>()
        && row.title() == title
    {
        return Some(row.clone());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if let Some(row) = row_titled(&widget, title) {
            return Some(row);
        }
        child = widget.next_sibling();
    }
    None
}

/// Show `page` in place of the one there, scrolled as far down as that
/// one was: rebuilding after a change (to a row near the bottom, say)
/// doesn't jump back to the top.
pub(super) fn replace_page(toolbar: &adw::ToolbarView, page: &adw::PreferencesPage) {
    let scrolled = |widget: &gtk::Widget| {
        let mut next = widget.first_child();
        while let Some(child) = next {
            if let Ok(scrolled) = child.clone().downcast::<gtk::ScrolledWindow>() {
                return Some(scrolled);
            }
            next = child.next_sibling();
        }
        None
    };
    let was = toolbar.content().as_ref().and_then(scrolled).map(|old| old.vadjustment().value());
    // The row that had the keyboard focus (the one just changed, often):
    // the same row on the new page gets it, rather than the back button.
    let focused = toolbar
        .root()
        .and_then(|root| root.focus())
        .filter(|focus| focus.is_ancestor(toolbar))
        .and_then(|focus| focus.ancestor(adw::PreferencesRow::static_type()))
        .and_downcast::<adw::PreferencesRow>()
        .map(|row| row.title());
    toolbar.set_content(Some(page));
    if let Some(title) = focused {
        glib::idle_add_local_once(glib::clone!(#[weak] page, move || {
            if let Some(row) = row_titled(page.upcast_ref(), &title) {
                row.grab_focus();
                // As if it had never left: the cursor after the text, not
                // all of it selected (as focusing a text field does).
                if let Some(entry) = row.downcast_ref::<adw::EntryRow>() {
                    entry.set_position(-1);
                }
            }
        }));
    }
    let Some(was) = was.filter(|was| *was > 0.0) else { return };
    let Some(adjustment) = scrolled(page.upcast_ref()).map(|new| new.vadjustment()) else { return };
    // Scrolled already, before it's first drawn: shown at the top for a
    // frame, then scrolled, it would flash its top (the app's icon). It has
    // no height yet, so room's made for that; laying it out keeps the
    // position, or as far as a shorter page goes.
    adjustment.set_upper(was + adjustment.page_size().max(1.0) + 1.0e5);
    adjustment.set_value(was);
    // In case laying it out didn't keep it: once it has its height, and
    // after that layout (scrolling during it moves the scrollbar, but not
    // what's shown). As far as it was, or as far as a shorter page goes.
    let handler = Rc::new(std::cell::Cell::new(None));
    let id = adjustment.connect_upper_notify(glib::clone!(#[strong] handler, move |adjustment| {
        if let Some(id) = handler.take() {
            adjustment.disconnect(id);
        }
        glib::idle_add_local_once(glib::clone!(#[weak] adjustment, move || {
            adjustment.set_value(was.min(adjustment.upper() - adjustment.page_size()));
        }));
    }));
    handler.set(Some(id));
}

/// The app's icon (see `widgets::IconRow`): what it shows, and a menu to
/// choose an image for every version, use one of its files (those of its
/// active version, listed), or go back to its own.
fn icon_row(ctx: &Ctx, app: &App, reload: &Rc<dyn Fn()>) -> adw::ActionRow {
    let state = ctx.store.state.borrow();
    let name = app.name.clone();
    let active = app.active().map(|version| version.version_name.clone());
    let core = active.as_ref().and_then(|version| state.core_folder(&name, version));
    let images: Vec<(String, PathBuf)> = core
        .as_ref()
        .map(|core| files::image_files(core).into_iter().map(|path| (path.clone(), core.join(&path))).collect())
        .unwrap_or_default();
    let chosen = state.app_folder(&name).and_then(|folder| files::find_icon(&folder)).is_some();
    let has_own = active.as_ref().and_then(|version| state.version_folder(&name, version)).and_then(|folder| files::find_version_icon(&folder)).is_some();
    let themed = files::themed_name(app);
    let setting = match (&app.icon_path, chosen) {
        (Some(path), _) => {
            let there = core.as_ref().and_then(|core| files::file_within(core, path)).is_some();
            IconSetting::FromFiles { path, missing: active.as_deref().filter(|_| !there) }
        }
        (None, true) => IconSetting::Image { url: app.icon_url.as_deref() },
        (None, false) => IconSetting::unchosen(app.own_icon, has_own, themed),
    };
    let texture = active.as_ref().and_then(|version| files::icon_file(&state, app, version)).and_then(|path| crate::library::load_icon(&path));
    let fallback = crate::library::no_icon_file(app);
    let row = IconRow::new();
    row.show(texture.as_ref(), &fallback, &setting, !images.is_empty(), themed.is_some(), has_own);
    drop(state);

    // Each change shown on the page, in the Library and in its desktop entry.
    let set = Rc::new(glib::clone!(#[strong] ctx, #[strong] reload, #[strong] name, move |choice: ops::IconChoice| {
        let result = ops::set(&mut ctx.store.state.borrow_mut(), Some(&name), ops::Setting::Icon(choice));
        ctx.report(result);
        reload();
    }));
    let actions = gio::SimpleActionGroup::new();
    let choose = gio::SimpleAction::new("choose", None);
    choose.connect_activate(glib::clone!(#[strong] ctx, #[strong] set, move |_, _| {
        glib::spawn_future_local(glib::clone!(#[strong] ctx, #[strong] set, async move {
            if let Some(bytes) = choose_icon_image(&ctx).await {
                set(ops::IconChoice::Image { bytes, url: None });
            }
        }));
    }));
    actions.add_action(&choose);
    let from_files = gio::SimpleAction::new("files", None);
    from_files.connect_activate(glib::clone!(#[strong] ctx, #[strong] set, move |_, _| {
        let set = set.clone();
        widgets::choose_image_file(&ctx, images.clone(), move |path| set(ops::IconChoice::FromFiles(path)));
    }));
    actions.add_action(&from_files);
    let theme = gio::SimpleAction::new("theme", None);
    theme.connect_activate(glib::clone!(#[strong] set, move |_, _| set(ops::IconChoice::Theme)));
    actions.add_action(&theme);
    let own = gio::SimpleAction::new("own", None);
    own.connect_activate(glib::clone!(#[strong] set, move |_, _| set(ops::IconChoice::Own)));
    actions.add_action(&own);
    row.row.insert_action_group("icon", Some(&actions));
    row.row
}

/// "Launch": runs the active version. Disabled, with the reason as its
/// tooltip, when there's nothing to run.
fn launch_button(ctx: &Ctx, state: &State, app: &App) -> gtk::Button {
    let button = gtk::Button::builder()
        .label("Launch")
        .halign(gtk::Align::Center)
        .margin_top(12)
        .css_classes(["pill", "suggested-action"])
        .build();
    if let Err(why) = ops::launch_command(state, app, &[]) {
        button.set_sensitive(false);
        button.set_tooltip_text(Some(&why));
        return button;
    }
    button.set_tooltip_text(Some(&format!("Run {}", app.active().map_or("", |v| v.version_name.as_str()))));
    let name = app.name.clone();
    button.connect_clicked(glib::clone!(#[strong] ctx, move |_| {
        let quit_early = glib::clone!(#[strong] ctx, move |why: String| ctx.toast(&why));
        match ops::launch(&ctx.store, &name, &[], quit_early) {
            Ok(done) => ctx.toast(&done.message),
            Err(why) => ctx.toast(&why),
        }
    }));
    button
}

/// The app's name, where it's kept, its homepage and how it runs: things
/// about the app itself, with no counterpart in Preferences.
fn general_group(ctx: &Ctx, app: &App, toolbar: &adw::ToolbarView, reload: &Rc<dyn Fn()>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("General").build();
    let name = app.name.clone();

    // Editing the name shows a ✓ button; pressing it (or Enter) renames.
    let name_row = adw::EntryRow::builder().title("Name").text(&name).show_apply_button(true).build();
    name_row.connect_apply(glib::clone!(
        #[strong] ctx,
        #[strong] name,
        #[weak] toolbar,
        move |row| {
            let result = ops::rename_app(&mut ctx.store.state.borrow_mut(), &name, &row.text());
            match result {
                Ok((new, done)) => {
                    ctx.report(Ok(done));
                    rebuild_later(&ctx, &new, &toolbar);
                }
                Err(message) => {
                    ctx.toast(&message);
                    row.set_text(&name);
                }
            }
        }
    ));
    group.add(&name_row);
    group.add(&icon_row(ctx, app, reload));
    group.add(&location_row(ctx, app, toolbar));
    let rebuild: Rc<dyn Fn()> = Rc::new(glib::clone!(#[strong] ctx, #[strong] name, #[weak] toolbar, move || rebuild_later(&ctx, &name, &toolbar)));
    group.add(&optional_row(ctx, &name, "Homepage", app.homepage_url.as_deref(), ops::Setting::Homepage, true, &rebuild));

    let executable = adw::SwitchRow::builder()
        .title("Executable")
        .subtitle("Allow this app's files to run as programs")
        .active(app.executable)
        .build();
    executable.connect_active_notify(glib::clone!(
        #[strong] ctx,
        #[strong] name,
        move |row| {
            let result = ops::set(&mut ctx.store.state.borrow_mut(), Some(&name), ops::Setting::Executable(row.is_active()));
            ctx.report(result);
        }
    ));
    group.add(&executable);
    group.add(&unpack_row(ctx, app, toolbar));

    let current = RunIn::ALL.iter().position(|r| *r == app.run_in).unwrap_or(0);
    let run_in = widgets::combo_row("Run in", &RunIn::ALL.map(RunIn::label), current, glib::clone!(
        #[strong] ctx,
        #[strong] name,
        #[weak] toolbar,
        #[upgrade_or] false,
        move |i| {
            let result = ops::set(&mut ctx.store.state.borrow_mut(), Some(&name), ops::Setting::RunIn(RunIn::ALL[i]));
            ctx.report(result);
            // The Launch button starts it there.
            rebuild_later(&ctx, &name, &toolbar);
            true
        }
    ));
    run_in.set_subtitle(widgets::RUN_IN);
    group.add(&run_in);

    // Like the name: saved with the ✓ button (or Enter), once it's right.
    let launch_options = adw::EntryRow::builder()
        .title("Launch options")
        .text(&app.launch_options)
        .show_apply_button(true)
        .build();
    // (Checked from the start too: `entwine.json` may have been edited by hand.)
    widgets::mark(&launch_options, crate::launch::check(&app.launch_options).is_ok());
    launch_options.connect_changed(|row| widgets::mark(row, crate::launch::check(&row.text()).is_ok()));
    launch_options.connect_apply(glib::clone!(
        #[strong] ctx,
        #[strong] name,
        #[weak] toolbar,
        move |row| {
            let options = row.text().trim().to_string();
            let result = ops::set(&mut ctx.store.state.borrow_mut(), Some(&name), ops::Setting::LaunchOptions(options));
            // The Launch button starts it this way.
            if ctx.report(result) {
                rebuild_later(&ctx, &name, &toolbar);
            }
        }
    ));
    group.add(&launch_options);
    widgets::explain(&group, widgets::RUN_IN_AND_LAUNCH_OPTIONS);
    for row in app_menu_rows(ctx, app, toolbar) {
        group.add(&row);
    }
    group
}

/// Unpack (see `App::unpack`), for an AppImage: turned on, the versions it
/// has are unpacked too, saying how that's going as it goes.
fn unpack_row(ctx: &Ctx, app: &App, toolbar: &adw::ToolbarView) -> adw::SwitchRow {
    let state = ctx.store.state.borrow();
    // Its active version can't run as it is: say so, as that's what fixes it.
    let stuck = app.active().filter(|version| !version.unpacked).and_then(|version| state.version_file(&app.name, version)).is_some_and(|file| {
        crate::inspect::kind_of(&file).is_ok_and(|kind| kind == crate::inspect::Kind::AppImage) && crate::appimage::needs_missing_fuse(&file)
    });
    let subtitle = match (stuck, app.unpack) {
        (true, _) => "Its active version needs FUSE 2 (libfuse.so.2) to run as an AppImage, which this computer doesn't have: \
                      unpacked, it runs without it",
        (false, true) => "Its versions run from their files, unpacked: they start faster, and run without FUSE, but take more room",
        (false, false) => "Run its versions from their files, unpacked: they start faster, and run without FUSE, but take more room",
    };
    let row = adw::SwitchRow::builder().title("Unpack").subtitle(subtitle).active(app.unpack).visible(app.kind == AppType::AppImage).build();
    if stuck {
        row.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        row.add_css_class("warning");
    }
    row.connect_active_notify(glib::clone!(
        #[strong] ctx,
        #[to_owned(rename_to = name)] app.name,
        #[weak] toolbar,
        move |row| {
            let on = row.is_active();
            let result = ops::set(&mut ctx.store.state.borrow_mut(), Some(&name), ops::Setting::Unpack(on));
            if !ctx.report(result) || !on {
                rebuild_later(&ctx, &name, &toolbar);
                return;
            }
            // The versions it has, too. (Not while they're being unpacked.)
            row.set_sensitive(false);
            glib::spawn_future_local(glib::clone!(
                #[strong] ctx,
                #[strong] name,
                #[weak] row,
                #[weak] toolbar,
                async move {
                    let status = |status: &str| row.set_subtitle(status);
                    match ops::unpack_versions(&ctx.store, &name, status).await {
                        Ok(done) => {
                            ctx.toast(&done.message);
                            ctx.report(Ok(done));
                        }
                        Err(why) => ctx.toast(&why),
                    }
                    rebuild_later(&ctx, &name, &toolbar);
                }
            ));
        }
    ));
    row
}

/// "Show in app launcher" (see `desktop_entry`), "Open in a terminal", and
/// its search keywords (for an app that's shown). An app with an entry of its own has that, and the switch
/// says so, with no way to change it from here (it's not Entwine's).
fn app_menu_rows(ctx: &Ctx, app: &App, toolbar: &adw::ToolbarView) -> Vec<adw::PreferencesRow> {
    use crate::desktop_entry::Status;
    let status = crate::desktop_entry::status(&ctx.store.state.borrow(), app);
    let theirs = matches!(status, Status::Apps { .. });
    let show = adw::SwitchRow::builder()
        .title("Show in app launcher")
        .subtitle(match &status {
            Status::Apps { file, .. } => format!("It made its own desktop entry file ({file}), so Entwine doesn't create one"),
            Status::Entwines(file) => format!("Entwine created its desktop entry file: {file}"),
            Status::None => "Creates a desktop entry file in ~/.local/share/applications".into(),
        })
        .active(app.desktop_entry || theirs)
        .sensitive(!theirs)
        .build();
    let terminal = adw::SwitchRow::builder()
        .title("Open in a terminal")
        .subtitle("Launch, and its desktop entry, run it in a terminal kept open once it ends: for a program without a window")
        .active(app.open_in_terminal)
        .build();
    let set = |setting: fn(bool) -> ops::Setting| {
        glib::clone!(#[strong] ctx, #[to_owned(rename_to = name)] app.name, #[weak] toolbar, move |row: &adw::SwitchRow| {
            let result = ops::set(&mut ctx.store.state.borrow_mut(), Some(&name), setting(row.is_active()));
            ctx.report(result);
            // To show what the entry is now.
            rebuild_later(&ctx, &name, &toolbar);
        })
    };
    show.connect_active_notify(set(ops::Setting::DesktopEntry));
    terminal.connect_active_notify(set(ops::Setting::Terminal));

    // Saved with the ✓ button (or Enter), like the name.
    let keywords = adw::EntryRow::builder()
        .title("Search keywords, separated by commas, semicolons or spaces")
        .text(app.keywords.join(", "))
        .show_apply_button(true)
        .visible(app.desktop_entry || theirs)
        .sensitive(!theirs)
        .tooltip_text(match theirs {
            true => "It made its own desktop entry file, which Entwine leaves as it is",
            false => "Words it's found by in the app launcher, besides its name",
        })
        .build();
    keywords.connect_apply(glib::clone!(#[strong] ctx, #[to_owned(rename_to = name)] app.name, #[weak] toolbar, move |row| {
        let words = crate::state::parse_keywords(&row.text());
        let result = ops::set(&mut ctx.store.state.borrow_mut(), Some(&name), ops::Setting::Keywords(words));
        ctx.report(result);
        // Shown as they were saved (one of each, separated by commas).
        rebuild_later(&ctx, &name, &toolbar);
    }));
    vec![show.upcast(), terminal.upcast(), keywords.upcast()]
}

/// Where the app's folder is: in the library folder, or a folder of its
/// own (another drive, say), with buttons to move it.
fn location_row(ctx: &Ctx, app: &App, toolbar: &adw::ToolbarView) -> adw::ActionRow {
    let state = ctx.store.state.borrow();
    let name = app.name.clone();
    let own = app.overrides.library_location.as_deref();
    let subtitle = match own {
        Some(location) => system::home_relative(location),
        None => format!("Library folder ({})", system::home_relative(&state.defaults.library_location)),
    };
    let row = adw::ActionRow::builder().title("Location").subtitle(subtitle).use_markup(false).build();
    let problem = state.location_problem(&name);
    if let Some(problem) = &problem {
        row.set_subtitle(problem);
        row.add_css_class("warning");
    }
    // Rebuilt once it's moved, to show where it is now.
    let rebuild = || glib::clone!(#[strong] ctx, #[to_owned] name, #[weak] toolbar, move || rebuild_later(&ctx, &name, &toolbar));
    if own.is_some() {
        let back = gtk::Button::builder()
            .icon_name("edit-undo-symbolic")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .tooltip_text("Move Back to the Library Folder")
            // Its files can't be moved while they can't be reached.
            .sensitive(problem.is_none())
            .build();
        let done = rebuild();
        back.connect_clicked(glib::clone!(#[strong] ctx, #[strong] name, move |_| crate::moving::back_to_library(&ctx, &name, done.clone())));
        row.add_suffix(&back);
    }
    let change = gtk::Button::builder()
        .label("Move…")
        .valign(gtk::Align::Center)
        .tooltip_text("Keep it in another folder")
        .sensitive(problem.is_none())
        .build();
    let done = rebuild();
    change.connect_clicked(glib::clone!(#[strong] ctx, #[strong] name, move |_| crate::moving::choose_for_app(&ctx, &name, done.clone())));
    row.add_suffix(&change);
    row
}

/// One of an app's options that it can be without (its Source, Pattern
/// or Homepage), as text: saved with the ✓ button (or Enter), and taken
/// away by emptying it. `link`: it's a web address, with a button that
/// opens it. `after`: what to redraw once it's saved.
pub(super) fn optional_row(
    ctx: &Ctx,
    name: &str,
    title: &str,
    value: Option<&str>,
    setting: fn(Option<String>) -> ops::Setting,
    link: bool,
    after: &Rc<dyn Fn()>,
) -> adw::EntryRow {
    let row = adw::EntryRow::builder().title(title).text(value.unwrap_or_default()).show_apply_button(true).build();
    if link {
        let open = gtk::Button::builder()
            .icon_name("adw-external-link-symbolic")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .tooltip_text("Open Link")
            .build();
        let can_open = |text: &str| text.starts_with("https://") || text.starts_with("http://");
        open.set_sensitive(can_open(value.unwrap_or_default()));
        row.connect_changed(glib::clone!(#[weak] open, move |row| open.set_sensitive(can_open(row.text().trim()))));
        open.connect_clicked(glib::clone!(#[strong] ctx, #[weak] row, move |_| {
            gtk::UriLauncher::new(row.text().trim()).launch(Some(&ctx.window), gio::Cancellable::NONE, |_| {});
        }));
        row.add_suffix(&open);
    }
    row.connect_apply(glib::clone!(
        #[strong] ctx,
        #[strong] after,
        #[to_owned] name,
        move |row| {
            let text = row.text().trim().to_string();
            let result = ops::set(&mut ctx.store.state.borrow_mut(), Some(&name), setting((!text.is_empty()).then_some(text)));
            ctx.report(result);
            // Shown as it was saved (a repository's page as the repository), or as
            // it still is, if it couldn't be.
            after();
        }
    ));
    row
}

fn folder_group(ctx: &Ctx, name: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    let open = |title: &str, folder: Option<std::path::PathBuf>| {
        let row = widgets::button_row(title, Some("folder-open-symbolic"));
        widgets::on_activated(&row, glib::clone!(#[strong] ctx, move || {
            if let Some(folder) = &folder {
                gtk::FileLauncher::new(Some(&gio::File::for_path(folder))).launch(Some(&ctx.window), gio::Cancellable::NONE, |_| {});
            }
        }));
        row
    };
    let state = ctx.store.state.borrow();
    group.add(&open("Open Folder", state.app_folder(name)));
    // Only once there is one: it's made when it's first needed.
    let data = state.data_folder(name).filter(|folder| folder.is_dir());
    if data.is_some() {
        group.add(&open("Open Data Folder", data));
    }
    // Only for an app with releases to download (see `recipe`).
    if let Some(recipe) = state.app(name).and_then(crate::recipe::Recipe::of) {
        let export = widgets::button_row("Export Recipe…", Some("document-save-symbolic"));
        let name = name.to_string();
        widgets::on_activated(&export, glib::clone!(#[strong] ctx, move || export_recipe(&ctx, &name, &recipe)));
        group.add(&export);
    }
    group
}

/// Save a recipe for the app, to share: anyone can add it from that.
fn export_recipe(ctx: &Ctx, name: &str, recipe: &crate::recipe::Recipe) {
    let json = recipe.to_json();
    let chooser = gtk::FileDialog::builder().title(format!("Export Recipe for {name}")).initial_name(format!("{name}.json")).build();
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        async move {
            // Cancelling the chooser counts as an error: nothing to do then.
            let Ok(file) = chooser.save_future(Some(&ctx.window)).await else { return };
            let Some(path) = file.path() else { return };
            match std::fs::write(&path, json) {
                Ok(()) => ctx.toast(&format!("Saved its recipe to {}", system::home_relative(&path))),
                Err(e) => ctx.toast(&format!("Couldn't save its recipe: {e}")),
            }
        }
    ));
}

fn remove_group(ctx: &Ctx, name: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    let remove = widgets::button_row("Remove from Library", None);
    remove.add_css_class("destructive-action");
    widgets::on_activated(&remove, glib::clone!(#[strong] ctx, #[to_owned] name, move || confirm_remove(&ctx, &name)));
    group.add(&remove);
    group
}

fn confirm_remove(ctx: &Ctx, name: &str) {
    use crate::desktop_entry::Status;
    let mut body = "All of its versions, and its data folder, will be moved to the Trash.".to_string();
    let state = ctx.store.state.borrow();
    match state.app(name).map(|app| crate::desktop_entry::status(&state, app)) {
        Some(Status::Apps { file, changed: true }) => body += &format!(" So will its desktop entry file, {file}."),
        Some(Status::Apps { file, changed: false }) => {
            body += &format!(" Its desktop entry file, {file}, stays: it made it itself, so Entwine leaves it to you.")
        }
        Some(Status::Entwines(_)) => body += " Its desktop entry file will be removed.",
        _ => {}
    }
    drop(state);
    let dialog = adw::AlertDialog::new(Some(&format!("Remove “{name}”?")), Some(&body));
    dialog.add_responses(&[("cancel", "_Cancel"), ("remove", "_Remove")]);
    dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(Some("remove"), glib::clone!(#[strong] ctx, #[to_owned] name, move |_, _| {
        let result = ops::remove_app(&mut ctx.store.state.borrow_mut(), &name);
        ctx.report(result);
        ctx.nav.pop_to_tag("main");
        ctx.library.refresh(&ctx);
    }));
    dialog.present(Some(&ctx.window));
}
