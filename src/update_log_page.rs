//! The Update Log page: every attempt to check for or install an update
//! (see `update_log`), newest first, filtered by app, result and where it
//! was made from.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::update_log::{self, Entry, Filter, Kind, Origin};
use crate::{Ctx, widgets};

/// Redraws the open page's entries.
pub type Redraw = Rc<dyn Fn()>;

const TAG: &str = "update-log";
/// How many entries are shown at first, and added by Show More: thousands
/// of rows at once would be slow.
const PAGE: usize = 200;

/// Open the log on top of what's showing, for one app or for all of them.
pub fn open(ctx: &Ctx, app: Option<&str>) {
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    let content = adw::PreferencesPage::new();
    toolbar.set_content(Some(&content));

    let filter = Rc::new(RefCell::new(Filter { app: app.map(str::to_string), ..Filter::default() }));
    let shown = Rc::new(Cell::new(PAGE));
    let list = Rc::new(RefCell::new(adw::PreferencesGroup::new()));
    content.add(&*list.borrow());

    // Redraws the entries. Holds the page only weakly: `Ctx` keeps this.
    let draw: Rc<dyn Fn()> = Rc::new_cyclic(|this: &std::rc::Weak<_>| {
        let this: std::rc::Weak<dyn Fn()> = this.clone();
        let content = content.downgrade();
        let filter = filter.clone();
        let list = list.clone();
        let shown = shown.clone();
        move || {
            let Some(content) = content.upgrade() else { return };
            let group = entries_group(&filter.borrow(), &shown, this.clone());
            content.remove(&*list.borrow());
            content.add(&group);
            list.replace(group);
        }
    });

    content.remove(&*list.borrow());
    content.add(&filters_group(&filter, &shown, &draw, app));
    content.add(&*list.borrow());
    draw();

    let page = adw::NavigationPage::builder().title("Update Log").tag(TAG).child(&toolbar).build();
    ctx.update_log_view.replace(Some(draw));
    // Already showing (opened again from Preferences): this one replaces it.
    if ctx.nav.visible_page().and_then(|page| page.tag()).as_deref() == Some(TAG) {
        let mut pages: Vec<adw::NavigationPage> = ctx.nav.navigation_stack().iter().filter_map(Result::ok).collect();
        pages.pop();
        pages.push(page);
        ctx.nav.replace(&pages);
    } else {
        ctx.nav.push(&page);
    }
}

/// Show what's new in the log, if it's open.
pub fn refresh(ctx: &Ctx) {
    let draw = ctx.update_log_view.borrow().clone();
    if let Some(draw) = draw {
        draw();
    }
}

fn filters_group(filter: &Rc<RefCell<Filter>>, shown: &Rc<Cell<usize>>, draw: &Rc<dyn Fn()>, app: Option<&str>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    let changed = {
        let shown = shown.clone();
        let draw = Rc::downgrade(draw);
        move || {
            shown.set(PAGE);
            if let Some(draw) = draw.upgrade() {
                draw();
            }
            true
        }
    };

    let mut apps: Vec<String> = update_log::read().into_iter().map(|entry| entry.app).collect();
    apps.extend(app.map(str::to_string));
    apps.sort_by_key(|app| app.to_lowercase());
    apps.dedup();
    let selected = app.and_then(|app| apps.iter().position(|a| a == app)).map_or(0, |i| i + 1);
    let names = apps.clone();
    let mut labels = vec!["All apps"];
    labels.extend(names.iter().map(String::as_str));
    group.add(&widgets::combo_row("App", &labels, selected, glib::clone!(#[strong] filter, #[strong] changed, move |i| {
        filter.borrow_mut().app = i.checked_sub(1).and_then(|i| apps.get(i).cloned());
        changed()
    })));

    let mut labels = vec!["All results"];
    labels.extend(Kind::ALL.map(Kind::label));
    group.add(&widgets::combo_row("Result", &labels, 0, glib::clone!(#[strong] filter, #[strong] changed, move |i| {
        filter.borrow_mut().kind = i.checked_sub(1).map(|i| Kind::ALL[i]);
        changed()
    })));

    let mut labels = vec!["Everywhere"];
    labels.extend(Origin::ALL.map(Origin::label));
    group.add(&widgets::combo_row("From", &labels, 0, glib::clone!(#[strong] filter, move |i| {
        filter.borrow_mut().origin = i.checked_sub(1).map(|i| Origin::ALL[i]);
        changed()
    })));
    group
}

fn entries_group(filter: &Filter, shown: &Rc<Cell<usize>>, redraw: std::rc::Weak<dyn Fn()>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    let entries: Vec<Entry> = update_log::read().into_iter().rev().filter(|entry| filter.matches(entry)).collect();
    if entries.is_empty() {
        let nothing = if *filter == Filter::default() { "No updates have been checked for or installed yet" } else { "Nothing matches these filters" };
        group.set_description(Some(nothing));
        return group;
    }
    for entry in entries.iter().take(shown.get()) {
        group.add(&entry_row(entry));
    }
    let more = entries.len().saturating_sub(shown.get());
    if more > 0 {
        let row = widgets::button_row(&format!("Show More ({more})"), None);
        widgets::on_activated(&row, glib::clone!(#[strong] shown, move || {
            shown.set(shown.get() + PAGE);
            if let Some(redraw) = redraw.upgrade() {
                redraw();
            }
        }));
        group.add(&row);
    }
    group
}

fn entry_row(entry: &Entry) -> adw::ActionRow {
    let mut lines = vec![entry.summary()];
    lines.extend(entry.file_details());
    lines.push(format!("{} · {}", entry.when(), entry.origin.label()));
    let row = adw::ActionRow::builder().title(&entry.app).subtitle(lines.join("\n")).subtitle_selectable(true).use_markup(false).build();
    let icon = match entry.kind {
        Kind::Installed => "emblem-ok-symbolic",
        Kind::Found => "software-update-available-symbolic",
        Kind::UpToDate => "object-select-symbolic",
        Kind::Skipped => "action-unavailable-symbolic",
        Kind::Failed => "dialog-warning-symbolic",
        Kind::UpdatedItself => "software-update-urgent-symbolic",
    };
    row.add_prefix(&gtk::Image::from_icon_name(icon));
    if entry.kind == Kind::Failed {
        row.add_css_class("warning");
    }
    if let Some(url) = &entry.release_url {
        let open = gtk::Button::builder()
            .icon_name("adw-external-link-symbolic")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .tooltip_text("Open Release on GitHub")
            .build();
        open.connect_clicked(glib::clone!(#[to_owned] url, move |button| {
            let window = button.root().and_downcast::<gtk::Window>();
            gtk::UriLauncher::new(&url).launch(window.as_ref(), gio::Cancellable::NONE, |_| {});
        }));
        row.add_suffix(&open);
    }
    row
}
