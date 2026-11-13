//! The Preferences dialog. This is GNOME's convention for app settings: it
//! opens from the main menu (or Ctrl+,) and every change applies and saves
//! immediately; there's no Save or Apply button.


use adw::prelude::*;
use gtk::{gio, glib};

use crate::Ctx;
use crate::widgets::{combo_row, version_limit_rows};
use crate::state::{DropAction, LibraryLayout, UpdateStrategy, VersionLimit};

pub fn show(ctx: &Ctx) {
    let page = adw::PreferencesPage::new();
    page.add(&library_group(ctx));
    page.add(&versions_group(ctx));
    page.add(&updates_group(ctx));

    let dialog = adw::PreferencesDialog::builder().title("Preferences").build();
    dialog.add(&page);
    dialog.present(Some(&ctx.window));
}

fn library_group(ctx: &Ctx) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Library").build();
    let state = ctx.state.borrow();

    let folder = adw::ActionRow::builder()
        .title("Library folder")
        .subtitle(state.overridable.install_location.display().to_string())
        .use_markup(false)
        .build();
    let change = gtk::Button::builder().label("Change…").valign(gtk::Align::Center).build();
    if !state.executables.is_empty() {
        // Existing apps live in the current folder, and moving them isn't
        // supported yet, so only allow a change while the library is empty.
        change.set_sensitive(false);
        change.set_tooltip_text(Some("Remove all apps from the library to choose a different folder"));
    }
    folder.add_suffix(&change);
    change.connect_clicked(glib::clone!(
        #[strong] ctx,
        #[weak] folder,
        move |_| {
            glib::spawn_future_local(glib::clone!(
                #[strong] ctx,
                async move {
                    let current = ctx.state.borrow().overridable.install_location.clone();
                    let chooser = gtk::FileDialog::builder()
                        .title("Choose Library Folder")
                        .initial_folder(&gio::File::for_path(&current))
                        .build();
                    // Cancelling the chooser counts as an error: nothing to do then.
                    let Ok(chosen) = chooser.select_folder_future(Some(&ctx.window)).await else { return };
                    let Some(path) = chosen.path() else { return };
                    folder.set_subtitle(&path.display().to_string());
                    ctx.update(|s| s.overridable.install_location = path);
                    // A folder that already has apps in it: offer to add them.
                    crate::library::check_library(&ctx);
                }
            ));
        }
    ));
    group.add(&folder);

    let actions = [DropAction::Copy, DropAction::Move];
    let selected = actions.iter().position(|a| *a == state.drop_action).unwrap_or(0);
    group.add(&combo_row(
        "When a file is added",
        &["Copy it into the library", "Move it into the library"],
        selected,
        glib::clone!(#[strong] ctx, move |i| {
            ctx.update(|s| s.drop_action = actions[i]);
            true
        }),
    ));

    let executable = adw::SwitchRow::builder()
        .title("Make new apps executable")
        .subtitle("Downloads usually can't run until they are")
        .active(state.make_executable)
        .build();
    executable.connect_active_notify(glib::clone!(#[strong] ctx, move |row| {
        let on = row.is_active();
        ctx.update(|s| s.make_executable = on);
    }));
    group.add(&executable);

    let layouts = [LibraryLayout::List, LibraryLayout::Grid];
    let selected = layouts.iter().position(|l| *l == state.library_layout).unwrap_or(0);
    group.add(&combo_row(
        "Show apps as",
        &["List", "Grid"],
        selected,
        glib::clone!(#[strong] ctx, move |i| {
            ctx.update(|s| s.library_layout = layouts[i]);
            ctx.library.refresh(&ctx);
            true
        }),
    ));
    group
}

fn versions_group(ctx: &Ctx) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Versions")
        .description("Each app can override this on its page")
        .build();
    let state = ctx.state.borrow();

    let current = state.overridable.version_limit;
    let start = match current {
        VersionLimit::Keep(n) => n,
        VersionLimit::Unlimited => state.min_global_limit().max(3),
    };
    // No "Default" here: this is the default.
    let (limit, keep) = version_limit_rows(None, Some(current), start, glib::clone!(
        #[strong] ctx,
        move |wanted| {
            // Never `None` ("Default"): it isn't one of the choices here.
            let Some(wanted) = wanted else { return Ok(()) };
            // Not below what any app using the default already has.
            let problem = ctx.state.borrow().global_limit_problem(wanted);
            if let Some(problem) = problem {
                ctx.toast(&problem);
                return Err(ctx.state.borrow().min_global_limit());
            }
            ctx.update(|s| s.overridable.version_limit = wanted);
            Ok(())
        }
    ));
    group.add(&limit);
    group.add(&keep);
    group
}

fn updates_group(ctx: &Ctx) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Updates")
        .description("Each app can override this on its page, which can also check for its latest version and install it. (Updating on a schedule isn't built yet; this choice is saved for when it is.)")
        .build();
    let current = ctx.state.borrow().overridable.update_strategy;
    let labels: Vec<&str> = UpdateStrategy::ALL.iter().map(|s| s.label()).collect();
    let selected = UpdateStrategy::ALL.iter().position(|s| *s == current).unwrap_or(0);
    group.add(&combo_row(
        "Auto update",
        &labels,
        selected,
        glib::clone!(#[strong] ctx, move |i| {
            ctx.update(|s| s.overridable.update_strategy = UpdateStrategy::ALL[i]);
            true
        }),
    ));
    group
}
