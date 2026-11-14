//! Moving apps' folders: one app to a folder of its own (another drive,
//! say) or back to the library folder, or every app in the library folder
//! to a new one.
//!
//! On the same drive, a move is a rename: instant, so nothing is shown. To
//! another drive, it's a copy, shown in a dialog with its progress and a
//! Cancel button; `entwine.json` is only changed once the copy is complete,
//! and the original is only deleted after that (see `files::Moved`).

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::widgets::home_relative;
use crate::{Ctx, ops};

/// Choose a folder to keep an app's folder in, and move it there.
/// `on_done` hears when it's been moved.
pub fn choose_for_app(ctx: &Ctx, name: &str, on_done: impl Fn() + 'static) {
    let name = name.to_string();
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        async move {
            let current = ctx.state.borrow().location_of(&name).to_path_buf();
            let Some(to) = choose_folder(&ctx, &format!("Move {name} To"), &current).await else { return };
            move_app(&ctx, &name, &to, on_done).await;
        }
    ));
}

/// Move an app's folder back into the library folder.
pub fn back_to_library(ctx: &Ctx, name: &str, on_done: impl Fn() + 'static) {
    let name = name.to_string();
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        async move {
            let library = ctx.state.borrow().overridable.install_location.clone();
            move_app(&ctx, &name, &library, on_done).await;
        }
    ));
}

/// Choose a new library folder, and move every app in the old one (not
/// those kept elsewhere) there. `on_done` hears when it's been changed.
pub fn choose_library_folder(ctx: &Ctx, on_done: impl Fn() + 'static) {
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        async move {
            let current = ctx.state.borrow().overridable.install_location.clone();
            let Some(to) = choose_folder(&ctx, "Choose Library Folder", &current).await else { return };
            move_library(&ctx, &to).await;
            on_done();
        }
    ));
}

/// Ask for a folder. `None` if the chooser was cancelled.
pub async fn choose_folder(ctx: &Ctx, title: &str, start: &Path) -> Option<PathBuf> {
    let chooser = gtk::FileDialog::builder().title(title).accept_label("_Choose").build();
    // (A folder that isn't there, like a drive that isn't connected, can't be started in.)
    if start.is_dir() {
        chooser.set_initial_folder(Some(&gio::File::for_path(start)));
    }
    // Cancelling the chooser counts as an error: nothing to do then.
    chooser.select_folder_future(Some(&ctx.window)).await.ok()?.path()
}

async fn move_app(ctx: &Ctx, name: &str, to: &Path, on_done: impl Fn()) {
    if ctx.state.borrow().location_of(name) == to {
        return;
    }
    if !check(ctx, &[name.to_string()], to).await {
        return;
    }
    let progress = Progress::new(ctx, &format!("Moving {name}"), to);
    match ops::move_app(&ctx.store(), name, to, |status| progress.update(status), &progress.cancel).await {
        Ok(done) => {
            ctx.toast(&done.message);
            ctx.report(Ok(done));
        }
        Err(failed) => ctx.toast(&failed.message(name)),
    }
    progress.close();
    ctx.library.refresh(ctx);
    on_done();
}

async fn move_library(ctx: &Ctx, to: &Path) {
    let names: Vec<String> = {
        let state = ctx.state.borrow();
        if state.overridable.install_location == to {
            return;
        }
        state.executables.iter().filter(|exe| exe.overridable.install_location.is_none()).map(|exe| exe.display_name.clone()).collect()
    };
    if !names.is_empty() && !check(ctx, &names, to).await {
        return;
    }
    let progress = Progress::new(ctx, "Moving the Library", to);
    let result = ops::move_library(&ctx.store(), to, |status| progress.update(status), &progress.cancel).await;
    progress.close();
    match result {
        Ok(done) => {
            if !names.is_empty() {
                ctx.toast(&done.message);
            }
            ctx.report(Ok(done));
            // A folder that already has apps in it: offer to add them.
            crate::library::check_library(ctx);
        }
        Err(why) => {
            ctx.toast(&why);
            ctx.library.refresh(ctx);
        }
    }
}

/// Whether the apps named can be moved to `to`, telling the user why not
/// if they can't. Asks first if programs can't run from there.
async fn check(ctx: &Ctx, names: &[String], to: &Path) -> bool {
    match ops::check_move(&ctx.store(), names, to) {
        Err(cant) => {
            alert(ctx, cant.heading, &cant.why, None).await;
            false
        }
        Ok(Some(warning)) => alert(ctx, "Programs Can't Run There", &warning, Some("_Move Anyway")).await,
        Ok(None) => true,
    }
}

/// The dialog a copy shows: where to, how far, and Cancel. It can't be
/// closed any other way while it's copying, and keeps the window from
/// being used meanwhile (nothing should change while files are moving).
struct Progress {
    dialog: adw::Dialog,
    bar: gtk::ProgressBar,
    detail: gtk::Label,
    cancel_button: gtk::Button,
    cancel: gio::Cancellable,
    window: adw::ApplicationWindow,
    shown: Cell<bool>,
}

impl Progress {
    fn new(ctx: &Ctx, title: &str, to: &Path) -> Rc<Progress> {
        let bar = gtk::ProgressBar::builder().show_text(true).build();
        let detail = gtk::Label::builder().css_classes(["dim-label", "caption"]).wrap(true).build();
        let cancel_button = gtk::Button::builder().label("_Cancel").use_underline(true).halign(gtk::Align::Center).css_classes(["pill"]).build();
        let destination = gtk::Label::builder().label(format!("To {}", home_relative(to))).wrap(true).build();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(24)
            .margin_start(24)
            .margin_end(24)
            .build();
        content.append(&destination);
        content.append(&bar);
        content.append(&detail);
        content.append(&cancel_button);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::builder().show_end_title_buttons(false).show_start_title_buttons(false).build());
        toolbar.set_content(Some(&content));
        let dialog = adw::Dialog::builder().title(title).content_width(420).can_close(false).child(&toolbar).build();
        let progress = Rc::new(Progress {
            dialog,
            bar,
            detail,
            cancel_button,
            cancel: gio::Cancellable::new(),
            window: ctx.window.clone(),
            shown: Cell::new(false),
        });
        progress.cancel_button.connect_clicked(glib::clone!(
            #[weak] progress,
            move |button| {
                progress.cancel.cancel();
                button.set_sensitive(false);
                button.set_label("Cancelling…");
            }
        ));
        progress
    }

    /// Show how it's going: shown only once there's a copy to watch (a
    /// move on the same drive is instant).
    fn update(&self, status: ops::MoveStatus) {
        if !self.shown.replace(true) {
            self.dialog.present(Some(&self.window));
        }
        match status {
            // The bar at `fraction` overall; under it, what's being moved
            // and how much of it is done.
            ops::MoveStatus::Copying { fraction, step, done, total } => {
                self.bar.set_fraction(fraction.clamp(0.0, 1.0));
                let amount = format!("{} of {}", glib::format_size(done), glib::format_size(total));
                self.detail.set_label(&if step.is_empty() { amount } else { format!("{step} · {amount}") });
            }
            ops::MoveStatus::Deleting => {
                self.detail.set_label("Deleting the original…");
                self.cancel_button.set_visible(false);
            }
        }
    }

    fn close(&self) {
        if self.shown.get() {
            self.dialog.force_close();
        }
    }
}

/// Show a message, and wait for it to be answered. With `proceed`, it has
/// that as a second button too: then returns whether it was chosen.
async fn alert(ctx: &Ctx, heading: &str, body: &str, proceed: Option<&str>) -> bool {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    match proceed {
        Some(label) => {
            dialog.add_responses(&[("cancel", "_Cancel"), ("proceed", label)]);
            dialog.set_response_appearance("proceed", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
        }
        None => dialog.add_response("cancel", "_OK"),
    }
    dialog.set_close_response("cancel");
    dialog.choose_future(Some(&ctx.window)).await == "proceed"
}
