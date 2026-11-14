//! An app's own page: its icon, name and Launch button, its versions,
//! updates and options. Opened from the Library.

mod updates;
mod versions;

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::library::{app_icon, grid_icon_size, summary};
use crate::state::{Executable, Outcome, RunIn, State, Target};
use crate::widgets::{self, IconEditor, choose_icon_image};
use crate::{Ctx, files, ops, recent};

pub use updates::Updates;
use updates::updates_group;
use versions::{version_limit_rows, versions_group};

/// Open an executable's page on top of the main view (with a back button).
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
                    if matches!(outcome, None | Some(Outcome::NewExecutable | Outcome::Active)) {
                        ctx.toast(status);
                    }
                    reload();
                }
            ));
            for file in files {
                recent::add_file(&ctx, &file, Target::VersionOf(name()), Some(on_done.clone()));
            }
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
            if ctx.state.borrow().app(&name).is_none() {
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

/// Build (or rebuild) the contents of an executable's page.
fn fill_app_page(ctx: &Ctx, name: &str, toolbar: &adw::ToolbarView) {
    // Called after every change, to show it.
    let reload: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak] toolbar,
        #[to_owned] name,
        move || rebuild_later(&ctx, &name, &toolbar)
    ));

    let state = ctx.state.borrow();
    let Some(exe) = state.app(name) else { return };
    let page = adw::PreferencesPage::new();

    // Big icon and name at the top.
    let hero = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
    hero.append(&icon_editor(ctx, &state, exe, &reload));
    hero.append(&gtk::Label::builder().label(name).css_classes(["title-1"]).wrap(true).build());
    hero.append(&gtk::Label::builder().label(summary(exe)).css_classes(["dim-label"]).wrap(true).build());
    hero.append(&launch_button(ctx, &state, exe));
    let hero_group = adw::PreferencesGroup::new();
    hero_group.add(&hero);
    page.add(&hero_group);
    page.add(&general_group(ctx, exe, toolbar));

    // Each override of a Preferences setting is in the group of the same
    // name there: Version limit in Versions, Auto update in Updates.
    let (updates, refresh_updates) = updates_group(ctx, &state, exe, &reload);
    let versions = versions_group(ctx, exe, &reload, false);
    let (limit, keep) = version_limit_rows(ctx, &state, exe, &refresh_updates);
    versions.add(&limit);
    versions.add(&keep);
    page.add(&versions);
    page.add(&updates);
    if let Some(group) = links_group(ctx, exe) {
        page.add(&group);
    }
    page.add(&folder_group(ctx, name));
    page.add(&remove_group(ctx, name));
    toolbar.set_content(Some(&page));
}

/// The app's big icon, with a pencil button on its corner for choosing a
/// different one. Once one is chosen, the button opens a menu that can
/// also go back to the app's own icon.
fn icon_editor(ctx: &Ctx, state: &State, exe: &Executable, reload: &Rc<dyn Fn()>) -> gtk::Overlay {
    // The same size as in the Library's grid.
    let icon = app_icon(state, exe, grid_icon_size(state));
    let Some(app_folder) = state.app_folder(&exe.display_name) else {
        return gtk::Overlay::builder().child(&icon).halign(gtk::Align::Center).build();
    };
    let editor = IconEditor::new(&icon, files::find_icon(&app_folder).is_some());

    let actions = gio::SimpleActionGroup::new();
    let choose = gio::SimpleAction::new("choose", None);
    choose.connect_activate(glib::clone!(
        #[strong] ctx,
        #[strong] reload,
        #[strong] app_folder,
        move |_, _| {
            glib::spawn_future_local(glib::clone!(
                #[strong] ctx,
                #[strong] reload,
                #[strong] app_folder,
                async move {
                    let Some(image) = choose_icon_image(&ctx).await else { return };
                    match files::save_icon(&app_folder, &image) {
                        Ok(()) => reload(),
                        Err(e) => ctx.toast(&format!("Couldn't save the icon: {e}")),
                    }
                }
            ));
        }
    ));
    actions.add_action(&choose);
    let reset = gio::SimpleAction::new("reset", None);
    reset.connect_activate(glib::clone!(
        #[strong] ctx,
        #[strong] reload,
        #[strong] app_folder,
        move |_, _| {
            match files::remove_icon(&app_folder) {
                Ok(()) => reload(),
                Err(e) => ctx.toast(&format!("Couldn't remove the icon: {e}")),
            }
        }
    ));
    actions.add_action(&reset);
    editor.overlay.insert_action_group("icon", Some(&actions));
    editor.overlay
}

/// "Launch": runs the active version. Disabled, with the reason as its
/// tooltip, when there's nothing to run.
fn launch_button(ctx: &Ctx, state: &State, exe: &Executable) -> gtk::Button {
    let button = gtk::Button::builder()
        .label("Launch")
        .halign(gtk::Align::Center)
        .margin_top(12)
        .css_classes(["pill", "suggested-action"])
        .build();
    if let Err(why) = ops::launch_command(state, exe, &[]) {
        button.set_sensitive(false);
        button.set_tooltip_text(Some(&why));
        return button;
    }
    button.set_tooltip_text(Some(&format!("Run {}", exe.active().map_or("", |v| v.version_name.as_str()))));
    let name = exe.display_name.clone();
    button.connect_clicked(glib::clone!(#[strong] ctx, move |_| {
        let quit_early = glib::clone!(#[strong] ctx, move |why: String| ctx.toast(&why));
        match ops::launch(&ctx.store(), &name, &[], quit_early) {
            Ok(done) => ctx.toast(&done.message),
            Err(why) => ctx.toast(&why),
        }
    }));
    button
}

/// The app's name and whether it may run: things about the app itself,
/// with no counterpart in Preferences.
fn general_group(ctx: &Ctx, exe: &Executable, toolbar: &adw::ToolbarView) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("General").build();
    let name = exe.display_name.clone();

    // Editing the name shows a ✓ button; pressing it (or Enter) renames.
    let name_row = adw::EntryRow::builder().title("Name").text(&name).show_apply_button(true).build();
    name_row.connect_apply(glib::clone!(
        #[strong] ctx,
        #[strong] name,
        #[weak] toolbar,
        move |row| {
            let result = ops::rename_app(&mut ctx.state.borrow_mut(), &name, &row.text());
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
    group.add(&location_row(ctx, exe, toolbar));

    let executable = adw::SwitchRow::builder()
        .title("Executable")
        .subtitle("Allow this app's files to run as programs")
        .active(exe.executable)
        .build();
    executable.connect_active_notify(glib::clone!(
        #[strong] ctx,
        #[strong] name,
        move |row| {
            let result = ops::set(&mut ctx.state.borrow_mut(), Some(&name), ops::Setting::Executable(row.is_active()));
            ctx.report(result);
        }
    ));
    group.add(&executable);

    let current = RunIn::ALL.iter().position(|r| *r == exe.run_in).unwrap_or(0);
    let run_in = widgets::combo_row("Run in", &RunIn::ALL.map(RunIn::label), current, glib::clone!(
        #[strong] ctx,
        #[strong] name,
        #[weak] toolbar,
        #[upgrade_or] false,
        move |i| {
            let result = ops::set(&mut ctx.state.borrow_mut(), Some(&name), ops::Setting::RunIn(RunIn::ALL[i]));
            ctx.report(result);
            // The Launch button starts it there.
            rebuild_later(&ctx, &name, &toolbar);
            true
        }
    ));
    group.add(&run_in);

    // Like the name: saved with the ✓ button (or Enter), once it's right.
    let launch_options = adw::EntryRow::builder()
        .title("Launch options")
        .text(&exe.launch_options)
        .show_apply_button(true)
        .build();
    // (Checked from the start too: `entwine.json` may have been edited by hand.)
    widgets::mark(&launch_options, crate::launch::check(&exe.launch_options).is_ok());
    launch_options.connect_changed(|row| widgets::mark(row, crate::launch::check(&row.text()).is_ok()));
    launch_options.connect_apply(glib::clone!(
        #[strong] ctx,
        #[strong] name,
        #[weak] toolbar,
        move |row| {
            let options = row.text().trim().to_string();
            let result = ops::set(&mut ctx.state.borrow_mut(), Some(&name), ops::Setting::LaunchOptions(options));
            // The Launch button starts it this way.
            if ctx.report(result) {
                rebuild_later(&ctx, &name, &toolbar);
            }
        }
    ));
    group.add(&launch_options);
    group.set_description(Some(widgets::RUN_IN_AND_LAUNCH_OPTIONS));
    group
}

/// Where the app's folder is: in the library folder, or a folder of its
/// own (another drive, say), with buttons to move it.
fn location_row(ctx: &Ctx, exe: &Executable, toolbar: &adw::ToolbarView) -> adw::ActionRow {
    let state = ctx.state.borrow();
    let name = exe.display_name.clone();
    let own = exe.overridable.install_location.as_deref();
    let subtitle = match own {
        Some(location) => widgets::home_relative(location),
        None => format!("Library folder ({})", widgets::home_relative(&state.overridable.install_location)),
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

/// Links to where the app comes from, if we know.
fn links_group(ctx: &Ctx, exe: &Executable) -> Option<adw::PreferencesGroup> {
    let links = [("Source", &exe.source_url), ("Homepage", &exe.homepage_url)];
    if links.iter().all(|(_, url)| url.is_none()) {
        return None;
    }
    let group = adw::PreferencesGroup::builder().title("Links").build();
    for (title, url) in links {
        let Some(url) = url else { continue };
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(url.as_str())
            .use_markup(false)
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
        let url = url.clone();
        row.connect_activated(glib::clone!(#[strong] ctx, move |_| {
            gtk::UriLauncher::new(&url).launch(Some(&ctx.window), gio::Cancellable::NONE, |_| {});
        }));
        group.add(&row);
    }
    Some(group)
}

fn folder_group(ctx: &Ctx, name: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    let open = |title: &str, folder: Option<std::path::PathBuf>| {
        let row = adw::ButtonRow::builder().title(title).start_icon_name("folder-open-symbolic").build();
        row.connect_activated(glib::clone!(#[strong] ctx, move |_| {
            if let Some(folder) = &folder {
                gtk::FileLauncher::new(Some(&gio::File::for_path(folder))).launch(Some(&ctx.window), gio::Cancellable::NONE, |_| {});
            }
        }));
        row
    };
    let state = ctx.state.borrow();
    group.add(&open("Open Folder", state.app_folder(name)));
    // Only once there is one: it's made when it's first needed.
    let data = state.data_folder(name).filter(|folder| folder.is_dir());
    if data.is_some() {
        group.add(&open("Open Data Folder", data));
    }
    // Only for an app with releases to download (see `recipe`).
    if let Some(recipe) = state.app(name).and_then(crate::recipe::Recipe::of) {
        let export = adw::ButtonRow::builder().title("Export Recipe…").start_icon_name("document-save-symbolic").build();
        let name = name.to_string();
        export.connect_activated(glib::clone!(#[strong] ctx, move |_| export_recipe(&ctx, &name, &recipe)));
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
                Ok(()) => ctx.toast(&format!("Saved its recipe to {}", widgets::home_relative(&path))),
                Err(e) => ctx.toast(&format!("Couldn't save its recipe: {e}")),
            }
        }
    ));
}

fn remove_group(ctx: &Ctx, name: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    let remove = adw::ButtonRow::builder().title("Remove from Library").build();
    // `add_css_class`, not the builder's `.css_classes(..)`: that would
    // replace the row's own style classes instead of adding to them.
    remove.add_css_class("destructive-action");
    remove.connect_activated(glib::clone!(#[strong] ctx, #[to_owned] name, move |_| confirm_remove(&ctx, &name)));
    group.add(&remove);
    group
}

fn confirm_remove(ctx: &Ctx, name: &str) {
    let dialog = adw::AlertDialog::new(
        Some(&format!("Remove {name}?")),
        Some("All of its versions, and its data folder, will be moved to the Trash."),
    );
    dialog.add_responses(&[("cancel", "_Cancel"), ("remove", "_Remove")]);
    dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(Some("remove"), glib::clone!(#[strong] ctx, #[to_owned] name, move |_, _| {
        let result = ops::remove_app(&mut ctx.state.borrow_mut(), &name);
        ctx.report(result);
        ctx.nav.pop_to_tag("main");
        ctx.library.refresh(&ctx);
    }));
    dialog.present(Some(&ctx.window));
}
