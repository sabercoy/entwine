//! The window's offer to install the running Entwine in its library (see
//! `ops::install_self`): asked once when it opens, if there's something to
//! offer (see `ops::should_offer`), and from "Install Entwine…" in its menu.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::ops::{self, Offer};
use crate::system::home_relative;
use crate::{Ctx, moving};

/// The menu's action, enabled while there's something to offer (its item
/// is hidden while it isn't: see `main`).
pub const ACTION: &str = "install-self";

/// Ask about installing Entwine. `on_opening`: asked by itself, as the
/// window opens, so "Not Now" means don't ask again for this version;
/// from the menu, it's just Cancel.
pub fn show(ctx: &Ctx, offer: Offer, on_opening: bool) {
    let state = ctx.store.state.borrow();
    let updates = if ops::SOURCE_URL.is_some() { ", and keeps itself up to date" } else { "" };
    let (heading, body) = match &offer {
        Offer::Install => (
            "Install Entwine?".to_string(),
            format!(
                "Entwine can keep itself in your library, as it keeps your apps: it's added to the app launcher, with its icon{updates}. \
                 Your apps, Entwine among them, go in the folder below."
            ),
        ),
        Offer::NewVersion { app } => (
            format!("Add Entwine {} to Your Library?", ops::VERSION),
            format!("This Entwine is newer than “{app}” in your library. Added as a new version of it, it's the one the app launcher starts."),
        ),
    };
    let dialog = adw::AlertDialog::builder().heading(heading).body(body).close_response("later").build();
    dialog.add_response("later", if on_opening { "_Not Now" } else { "_Cancel" });
    dialog.add_response("install", if matches!(offer, Offer::Install) { "_Install" } else { "_Add" });
    dialog.set_response_appearance("install", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("install"));

    // The library folder: its own choice, while the library's empty (once
    // it isn't, moving it is Preferences' Move, which moves its apps too).
    let chosen: Rc<RefCell<Option<PathBuf>>> = Rc::default();
    if offer == Offer::Install {
        let library = state.defaults.library_location.clone();
        let row = adw::ActionRow::builder()
            .title("Library folder")
            .subtitle(home_relative(&library))
            .subtitle_selectable(true)
            .use_markup(false)
            .build();
        let empty = state.apps.iter().all(|app| app.overrides.library_location.is_some());
        let change = gtk::Button::builder().label("Change…").valign(gtk::Align::Center).visible(empty).build();
        row.add_suffix(&change);
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
        list.append(&row);
        let problem = gtk::Label::builder().wrap(true).xalign(0.0).visible(false).css_classes(["error"]).build();
        let note = gtk::Label::builder()
            .label("You can change these later, in Preferences and on Entwine's page in the library.")
            .wrap(true)
            .xalign(0.0)
            .css_classes(["dim-label"])
            .build();
        let extra = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
        extra.append(&list);
        extra.append(&problem);
        extra.append(&note);
        dialog.set_extra_child(Some(&extra));
        change.connect_clicked(glib::clone!(
            #[strong] ctx,
            #[strong] chosen,
            #[weak] dialog,
            #[weak] row,
            #[weak] problem,
            move |_| {
                glib::spawn_future_local(glib::clone!(
                    #[strong] ctx,
                    #[strong] chosen,
                    async move {
                        let start = chosen.borrow().clone().unwrap_or_else(|| ctx.store.state.borrow().defaults.library_location.clone());
                        let Some(folder) = moving::choose_folder(&ctx, "Keep Apps In", &start).await else { return };
                        let why = ops::install_folder_problem(&ctx.store.state.borrow(), &folder);
                        row.set_subtitle(&home_relative(&folder));
                        problem.set_label(why.as_deref().unwrap_or_default());
                        problem.set_visible(why.is_some());
                        dialog.set_response_enabled("install", why.is_none());
                        chosen.replace(Some(folder));
                    }
                ));
            }
        ));
    }
    drop(state);

    dialog.connect_response(None, glib::clone!(
        #[strong] ctx,
        move |_, response| match response {
            "install" => install(&ctx, chosen.borrow().clone()),
            _ if on_opening => {
                let done = ops::decline_install(&mut ctx.store.state.borrow_mut());
                ctx.report(Ok(done));
            }
            _ => {}
        }
    ));
    dialog.present(Some(&ctx.window));
}

/// Install it, saying how that's going, and show it in the library.
fn install(ctx: &Ctx, folder: Option<PathBuf>) {
    ctx.toast("Installing Entwine…");
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        async move {
            match ops::install_self(&ctx.store, folder, |_| {}).await {
                Ok(done) => {
                    ctx.toast(&done.message);
                    ctx.report(Ok(done));
                }
                Err(why) => ctx.toast(&format!("Couldn't install Entwine: {why}")),
            }
            refresh(&ctx);
            ctx.library.refresh(&ctx);
            crate::check_sync(&ctx);
        }
    ));
}

/// Enable "Install Entwine…" in the menu while there's something to offer.
pub fn refresh(ctx: &Ctx) {
    let offer = ops::install_offer(&ctx.store.state.borrow()).is_some();
    let action = ctx.window.application().and_then(|app| app.lookup_action(ACTION)).and_downcast::<gio::SimpleAction>();
    if let Some(action) = action {
        action.set_enabled(offer);
    }
}
