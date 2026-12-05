//! What can be done to the library, apart from how it's shown. Each
//! function makes one change (to the state, and to whatever files on disk
//! go with it), saves it, and says how it went. The window and the command
//! line both go through these, so the two always behave the same.

// Shared by the modules below, which each start with `use super::*`.
use std::cell::{Cell, RefCell};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::addition::Addition;
use crate::files::Item;
use crate::inspect::Inspection;
use crate::releases::{self, Found, Release};
use crate::state::{self, CORE, AddAction, LibraryLayout, Outcome, Plan, RunIn, State, Target, AutoUpdate, VERSIONS, VersionLimit};
use crate::scan::{self, Unknown};
use crate::system::home_relative;
use crate::{files, inspect};

mod add;
mod changes;
mod icons;
mod launching;
mod library;
mod moves;
mod own;
mod recipes;
mod settings;
#[cfg(test)]
mod tests;
mod unpacking;
mod updates;

pub use add::*;
pub use changes::*;
pub use icons::*;
pub use launching::*;
pub use library::*;
pub use moves::*;
pub use own::*;
pub use recipes::*;
pub use settings::*;
pub use unpacking::*;
pub use updates::*;

/// The library, and what's being done to it. Changes that take a while let
/// go of it while they wait (for a copy or a download), so it can change
/// meanwhile (in the window, say). Cheap to clone: clones share the same
/// library.
#[derive(Clone, Default)]
pub struct Store {
    // `Rc<RefCell<..>>` is the usual way to share mutable state between
    // GTK callbacks: `Rc` lets several closures own it, `RefCell` lets any
    // of them change it (checked at runtime instead of by the compiler).
    pub state: Rc<RefCell<State>>,
    /// How many installs (and moves) are running: see [`Installing`].
    pub installing: Rc<Cell<usize>>,
    /// The apps launched from here that are still running, by name (once
    /// for each time). Not ones started some other way.
    pub running: Rc<RefCell<Vec<String>>>,
}

/// Counts as a running install for as long as it exists. Rust drops it
/// (calling `drop` below) when it goes out of scope, however the install
/// ends — finished, failed or returned early — so the count can't get
/// stuck. While any is running, a rescan leaves partial copies alone.
pub struct Installing(Rc<Cell<usize>>);

impl Installing {
    pub fn start(count: &Rc<Cell<usize>>) -> Self {
        count.set(count.get() + 1);
        Installing(count.clone())
    }
}

impl Drop for Installing {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// "It doesn't…" as "it doesn't…", to go on in the middle of a sentence
/// (after a colon, say).
pub fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_lowercase().chain(chars).collect()).unwrap_or_default()
}

/// How a change went, for showing however suits: toasts in the window,
/// or lines on a terminal.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Done {
    /// What was done, e.g. `Removed “Foo”`.
    pub message: String,
    /// What went wrong along the way, though the change itself was made
    /// (a folder that couldn't be moved to the Trash, say).
    pub problems: Vec<String>,
}

impl Done {
    fn new(message: impl Into<String>) -> Done {
        Done { message: message.into(), problems: Vec::new() }
    }

    /// Save the state, noting it if that fails, and bring the desktop entries
    /// in step with it (see `desktop_entry::sync`).
    fn saved(mut self, state: &State) -> Done {
        if let Some(problem) = state.save_problem() {
            self.problems.push(problem);
        }
        self.problems.extend(crate::desktop_entry::sync(state).problems);
        self
    }

    /// Move a folder to the Trash, and say so (or that it couldn't be).
    fn trash(&mut self, folder: &std::path::Path) {
        match files::trash(folder) {
            Ok(()) => self.message += "; its folder is in the Trash",
            Err(e) => self.problems.push(format!("Couldn't move {} to the Trash: {}", folder.display(), e.message())),
        }
    }
}

fn not_in_library(name: &str) -> String {
    format!("“{name}” isn't in the library")
}
