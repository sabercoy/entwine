//! The Preferences dialog. This is GNOME's convention for app settings: it
//! opens from the main menu (or Ctrl+,) and every change applies and saves
//! immediately; there's no Save or Apply button.


use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::{Ctx, on_path, ops, schedule};
use crate::widgets::{combo_row, home_relative, version_limit_rows};
use crate::state::{AddAction, LibraryLayout, AutoUpdate, VersionLimit};

pub fn show(ctx: &Ctx) {
    let page = adw::PreferencesPage::new();
    page.add(&library_group(ctx));
    page.add(&versions_group(ctx));
    page.add(&updates_group(ctx));
    page.add(&command_line_group(ctx));

    let dialog = adw::PreferencesDialog::builder().title("Preferences").build();
    dialog.add(&page);
    dialog.present(Some(&ctx.window));
}

fn library_group(ctx: &Ctx) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Library").build();
    let state = ctx.state.borrow();

    // Apps kept in a folder of their own stay where they are.
    let folder = adw::ActionRow::builder()
        .title("Library folder")
        .subtitle(home_relative(&state.defaults.library_location))
        .use_markup(false)
        .build();
    let change = gtk::Button::builder()
        .label("Change…")
        .valign(gtk::Align::Center)
        .tooltip_text("Choose another folder, and move the apps in this one there")
        .build();
    folder.add_suffix(&change);
    change.connect_clicked(glib::clone!(
        #[strong] ctx,
        #[weak] folder,
        move |_| {
            let shown = glib::clone!(#[strong] ctx, #[weak] folder, move || {
                folder.set_subtitle(&home_relative(&ctx.state.borrow().defaults.library_location));
            });
            crate::moving::choose_library_folder(&ctx, shown);
        }
    ));
    group.add(&folder);

    let actions = [AddAction::Copy, AddAction::Move];
    let selected = actions.iter().position(|a| *a == state.add_action).unwrap_or(0);
    group.add(&combo_row(
        "When a file is added",
        &["Copy it into the library", "Move it into the library"],
        selected,
        glib::clone!(#[strong] ctx, move |i| {
            let result = ops::set(&mut ctx.state.borrow_mut(), None, ops::Setting::AddAction(actions[i]));
            ctx.report(result)
        }),
    ));

    let executable = adw::SwitchRow::builder()
        .title("Make new apps executable")
        .subtitle("Downloads usually can't run until they are")
        .active(state.make_executable)
        .build();
    executable.connect_active_notify(glib::clone!(#[strong] ctx, move |row| {
        let result = ops::set(&mut ctx.state.borrow_mut(), None, ops::Setting::MakeExecutable(row.is_active()));
        ctx.report(result);
    }));
    group.add(&executable);

    let layouts = [LibraryLayout::List, LibraryLayout::Grid];
    let selected = layouts.iter().position(|l| *l == state.library_layout).unwrap_or(0);
    group.add(&combo_row(
        "Show apps as",
        &["List", "Grid"],
        selected,
        glib::clone!(#[strong] ctx, move |i| {
            let result = ops::set(&mut ctx.state.borrow_mut(), None, ops::Setting::LibraryLayout(layouts[i]));
            ctx.library.refresh(&ctx);
            ctx.report(result)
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

    let current = state.defaults.version_limit;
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
            let result = ops::set(&mut ctx.state.borrow_mut(), None, ops::Setting::VersionLimit(Some(wanted)));
            if !ctx.report(result) {
                return Err(ctx.state.borrow().min_global_limit());
            }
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
        .description("Apps released on GitHub are checked for a newer release, and it's installed, in the background: also while Entwine is closed. Each app can override this on its page, which can also check and install now.")
        .build();
    let current = ctx.state.borrow().defaults.auto_update;
    let labels: Vec<&str> = AutoUpdate::ALL.iter().map(|s| s.label()).collect();
    let selected = AutoUpdate::ALL.iter().position(|s| *s == current).unwrap_or(0);
    let (background, last_run, refresh) = background_rows(ctx);
    group.add(&combo_row(
        "Auto update",
        &labels,
        selected,
        glib::clone!(#[strong] ctx, #[strong] refresh, move |i| {
            let result = ops::set(&mut ctx.state.borrow_mut(), None, ops::Setting::AutoUpdate(Some(AutoUpdate::ALL[i])));
            let made = ctx.report(result);
            // (Which sets the timer up, or takes it away.)
            refresh();
            made
        }),
    ));
    group.add(&background);
    group.add(&last_run);
    group
}

fn command_line_group(ctx: &Ctx) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Command Line")
        .description("Entwine can also be used from a terminal: entwine --help says how")
        .build();
    let add = adw::SwitchRow::builder()
        .title("Add to PATH")
        .subtitle("So entwine can be typed in a terminal, from any folder, without its full path")
        .active(ctx.state.borrow().add_to_path)
        .build();
    let link = adw::ActionRow::builder().title("Link").use_markup(false).build();
    let sync_button = gtk::Button::builder()
        .label("Sync")
        .valign(gtk::Align::Center)
        .tooltip_text("Make or remove the link, as Add to PATH says, to this copy of Entwine")
        .build();
    link.add_suffix(&sync_button);
    let refresh: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak] link,
        #[weak] sync_button,
        move || {
            let wanted = ctx.state.borrow().add_to_path;
            let status = on_path::status();
            link.set_subtitle(&status.summary(wanted));
            // Nothing to say while it's off, and nothing's left behind.
            let problem = status.problem(wanted).is_some();
            link.set_visible(wanted || problem);
            sync_button.set_visible(status.fixable(wanted));
            if problem {
                link.add_css_class("warning");
            } else {
                link.remove_css_class("warning");
            }
            crate::check_sync(&ctx);
        }
    ));
    add.connect_active_notify(glib::clone!(#[strong] ctx, #[strong] refresh, move |row| {
        let result = ops::set(&mut ctx.state.borrow_mut(), None, ops::Setting::AddToPath(row.is_active()));
        ctx.report(result);
        refresh();
    }));
    sync_button.connect_clicked(glib::clone!(#[strong] ctx, #[strong] refresh, move |_| {
        if let Err(why) = on_path::sync(ctx.state.borrow().add_to_path) {
            ctx.toast(&why);
        }
        refresh();
    }));
    refresh();
    group.add(&add);
    group.add(&link);
    group
}

/// The timer that updates apps in the background, as systemd has it (see
/// `schedule::status`): whether it's working, with a button to sync it if
/// it isn't, and how its last run went. With what refreshes them.
fn background_rows(ctx: &Ctx) -> (adw::ActionRow, adw::ActionRow, Rc<dyn Fn()>) {
    let background = adw::ActionRow::builder().title("In the background").use_markup(false).build();
    let sync_button = gtk::Button::builder()
        .label("Sync")
        .valign(gtk::Align::Center)
        .tooltip_text("Set the timer up and start it, or take it away, as Auto update says")
        .build();
    background.add_suffix(&sync_button);
    let last_run = adw::ActionRow::builder().title("Last run").use_markup(false).build();
    let refresh: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak] background,
        #[weak] sync_button,
        #[weak] last_run,
        move || {
            let wanted = schedule::wanted(&ctx.state.borrow());
            let status = schedule::status();
            background.set_subtitle(&status.summary(wanted));
            let problem = status.problem(wanted).is_some();
            sync_button.set_visible(status.fixable(wanted));
            if problem {
                background.add_css_class("warning");
            } else {
                background.remove_css_class("warning");
            }
            // The window's banner says the same.
            crate::check_sync(&ctx);
            // What it printed: what it installed, or what went wrong.
            match status.last_run() {
                Some((how, output)) => {
                    let lines: Vec<&str> = std::iter::once(how.as_str()).chain(output.iter().map(String::as_str)).collect();
                    last_run.set_subtitle(&lines.join("\n"));
                    last_run.set_visible(true);
                }
                None => last_run.set_visible(false),
            }
        }
    ));
    sync_button.connect_clicked(glib::clone!(
        #[strong] ctx,
        #[strong] refresh,
        move |_| {
            if let Err(why) = schedule::sync(schedule::wanted(&ctx.state.borrow())) {
                ctx.toast(&why);
            }
            refresh();
        }
    ));
    refresh();
    (background, last_run, refresh)
}
