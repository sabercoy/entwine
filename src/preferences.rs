//! The Preferences dialog. This is GNOME's convention for app settings: it
//! opens from the main menu (or Ctrl+,) and every change applies and saves
//! immediately; there's no Save or Apply button.


use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::{Ctx, on_path, ops, schedule};
use crate::system::home_relative;
use crate::widgets::{self, combo_row, version_limit_rows};
use crate::state::{AddAction, AutoUpdate, LibraryLayout, State, VersionLimit};

pub fn show(ctx: &Ctx) {
    let page = adw::PreferencesPage::new();
    page.add(&library_group(ctx));
    page.add(&versions_group(ctx));
    page.add(&updates_group(ctx));
    page.add(&command_line_group(ctx));

    let dialog = adw::PreferencesDialog::builder().title("Preferences").build();
    dialog.add(&page);
    widgets::present_roomy(&dialog, ctx, 640);
}

fn library_group(ctx: &Ctx) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Library").build();
    let state = ctx.store.state.borrow();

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
                folder.set_subtitle(&home_relative(&ctx.store.state.borrow().defaults.library_location));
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
            let result = ops::set(&mut ctx.store.state.borrow_mut(), None, ops::Setting::AddAction(actions[i]));
            ctx.report(result)
        }),
    ));

    let executable = adw::SwitchRow::builder()
        .title("Make new apps executable")
        .subtitle("Downloads usually can't run until they are")
        .active(state.make_executable)
        .build();
    executable.connect_active_notify(glib::clone!(#[strong] ctx, move |row| {
        let result = ops::set(&mut ctx.store.state.borrow_mut(), None, ops::Setting::MakeExecutable(row.is_active()));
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
            let result = ops::set(&mut ctx.store.state.borrow_mut(), None, ops::Setting::LibraryLayout(layouts[i]));
            ctx.library.refresh(&ctx);
            ctx.report(result)
        }),
    ));
    group
}

fn versions_group(ctx: &Ctx) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Versions")
        .build();
    widgets::explain(&group, "Each app can override this on its page.");
    let state = ctx.store.state.borrow();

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
            let result = ops::set(&mut ctx.store.state.borrow_mut(), None, ops::Setting::VersionLimit(Some(wanted)));
            if !ctx.report(result) {
                return Err(ctx.store.state.borrow().min_global_limit());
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
        .build();
    widgets::explain(
        &group,
        "Apps with a source are checked for a newer release, and it's installed, in the background: also while Entwine \
         is closed. Each app can override this on its page, which can also check and install now.",
    );
    let current = ctx.store.state.borrow().defaults.auto_update;
    let labels: Vec<&str> = AutoUpdate::ALL.iter().map(|s| s.label()).collect();
    let selected = AutoUpdate::ALL.iter().position(|s| *s == current).unwrap_or(0);
    let (background, last_run, refresh) = background_rows(ctx);
    group.add(&combo_row(
        "Auto update",
        &labels,
        selected,
        glib::clone!(#[strong] ctx, #[strong] refresh, move |i| {
            let result = ops::set(&mut ctx.store.state.borrow_mut(), None, ops::Setting::AutoUpdate(Some(AutoUpdate::ALL[i])));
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
        .build();
    widgets::explain(&group, "Entwine can also be used from a terminal: entwine --help says how.");
    let add = adw::SwitchRow::builder()
        .title("Add to PATH")
        .subtitle("So entwine can be typed in a terminal, from any folder, without its full path")
        .active(ctx.store.state.borrow().add_to_path)
        .build();
    let link = SyncRow::new("Link", "Make or remove the link, as Add to PATH says, to this copy of Entwine");
    let refresh: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak(rename_to = row)] link.row,
        #[weak(rename_to = button)] link.button,
        move || {
            let link = SyncRow { row, button };
            let wanted = ctx.store.state.borrow().add_to_path;
            let status = on_path::status(&ctx.store.state.borrow());
            let problem = status.problem(wanted).is_some();
            link.show(&ctx, &status.summary(wanted), problem, status.fixable(wanted));
            // Nothing to say while it's off, and nothing's left behind.
            link.row.set_visible(wanted || problem);
        }
    ));
    add.connect_active_notify(glib::clone!(#[strong] ctx, #[strong] refresh, move |row| {
        let result = ops::set(&mut ctx.store.state.borrow_mut(), None, ops::Setting::AddToPath(row.is_active()));
        ctx.report(result);
        refresh();
    }));
    link.on_sync(ctx, on_path::sync, &refresh);
    refresh();
    group.add(&add);
    group.add(&link.row);
    group
}

/// The timer that updates apps in the background, as systemd has it (see
/// `schedule::status`): whether it's working, with a button to sync it if
/// it isn't, and how its last run went. With what refreshes them.
fn background_rows(ctx: &Ctx) -> (adw::ActionRow, adw::ActionRow, Rc<dyn Fn()>) {
    let background = SyncRow::new("In the background", "Set the timer up and start it, or take it away, as Auto update says");
    let last_run = adw::ActionRow::builder().title("Last run").use_markup(false).build();
    let log = gtk::Button::builder().label("View Log").valign(gtk::Align::Center).tooltip_text("Every update attempt, and how it went").build();
    log.connect_clicked(glib::clone!(#[strong] ctx, move |button| {
        // It opens in the window, behind this dialog.
        if let Some(dialog) = button.ancestor(adw::Dialog::static_type()).and_downcast::<adw::Dialog>() {
            dialog.close();
        }
        crate::update_log_page::open(&ctx, None);
    }));
    last_run.add_suffix(&log);
    let refresh: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak(rename_to = row)] background.row,
        #[weak(rename_to = button)] background.button,
        #[weak] last_run,
        move || {
            let background = SyncRow { row, button };
            let wanted = schedule::wanted(&ctx.store.state.borrow());
            let status = schedule::status(&ctx.store.state.borrow());
            background.show(&ctx, &status.summary(wanted), status.problem(wanted).is_some(), status.fixable(wanted));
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
    background.on_sync(ctx, schedule::sync, &refresh);
    refresh();
    (background.row, last_run, refresh)
}

/// A row saying whether the system is in sync with a preference, where
/// that's outside Entwine's own files (Auto update's timer, Add to
/// PATH's link: see `ops::out_of_sync`), with a Sync button for when
/// syncing can help.
struct SyncRow {
    row: adw::ActionRow,
    button: gtk::Button,
}

impl SyncRow {
    fn new(title: &str, tooltip: &str) -> SyncRow {
        let row = adw::ActionRow::builder().title(title).use_markup(false).build();
        let button = gtk::Button::builder().label("Sync").valign(gtk::Align::Center).tooltip_text(tooltip).build();
        row.add_suffix(&button);
        SyncRow { row, button }
    }

    /// Show how it is: `summary`, as a warning if there's a `problem`,
    /// with the Sync button if syncing can put it right. The window's
    /// banner says the same, so it's brought up to date too.
    fn show(&self, ctx: &Ctx, summary: &str, problem: bool, fixable: bool) {
        self.row.set_subtitle(summary);
        self.button.set_visible(fixable);
        if problem {
            self.row.add_css_class("warning");
        } else {
            self.row.remove_css_class("warning");
        }
        crate::check_sync(ctx);
    }

    /// What the Sync button does: `sync`, saying what changed (or why it
    /// couldn't), then `refresh`.
    fn on_sync(&self, ctx: &Ctx, sync: impl Fn(&State) -> Result<Option<String>, String> + 'static, refresh: &Rc<dyn Fn()>) {
        self.button.connect_clicked(glib::clone!(
            #[strong] ctx,
            #[strong] refresh,
            move |_| {
                match sync(&ctx.store.state.borrow()) {
                    Ok(Some(change)) => ctx.toast(&change),
                    Ok(None) => {}
                    Err(why) => ctx.toast(&why),
                }
                refresh();
            }
        ));
    }
}
