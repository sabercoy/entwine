//! The command line: `entwine <command>` changes the library without the
//! window (`entwine remove Foo`, say); plain `entwine` opens the window.
//!
//! Entwine runs once per session (GApplication's single instance): a
//! command typed while the window is open is handed to the window's
//! process and carried out there, so only one process ever changes
//! `entwine.json`, and the window shows the change. What the command
//! prints still appears on the terminal it was typed in, and the process
//! started there exits with the command's status.
//!
//! The arguments are first checked in the process they were typed into
//! ([`prepare`]): that one has the terminal, so it prints help and
//! mistakes, and asks before removing an app.

use std::ffi::OsString;
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use adw::prelude::*;
use clap::{Parser, Subcommand};
use gtk::{gio, glib};

use crate::adding::Place;
use crate::releases::{self, Found};
use crate::state::{CORE, DropAction, LibraryLayout, Outcome, RunIn, State, Target, UpdateStrategy, VersionLimit};
use crate::sync::Unknown;
use crate::{Shared, app_page, inspect, ops};

#[derive(Parser)]
#[command(name = crate::APP_NAME, version, about = "A library of AppImages, programs and scripts. With no command, opens its window.")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// List the apps in the library
    List {
        /// Print each app's entry in entwine.json, as JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove an app, moving its folder (all its versions, and its data) to
    /// the Trash; or, given a version, just that version
    Remove {
        app: String,
        version: Option<String>,
        /// Don't ask before removing an app
        #[arg(short, long)]
        yes: bool,
    },
    /// Rename an app, and its folder to match
    Rename { app: String, new_name: String },
    /// Pin a version of an app: it's the one that runs, even once newer ones are added
    Pin { app: String, version: String },
    /// Unpin an app, so its newest version runs
    Unpin { app: String },
    /// Add a program (a file, or a folder with one in it) to the library,
    /// with what the Add to Library form would suggest, unless told otherwise
    Add {
        path: PathBuf,
        /// Add it as a new version of this app (otherwise, as a new app)
        #[arg(long, value_name = "APP")]
        to: Option<String>,
        /// The app's name (otherwise, from the file or folder)
        #[arg(long, conflicts_with = "to")]
        name: Option<String>,
        /// The version's name (otherwise, from the file or folder)
        #[arg(long)]
        version: Option<String>,
        /// For a folder with several programs: the app's, as a path within the folder
        #[arg(long)]
        program: Option<String>,
        /// Where something beside the program (or in its folder) goes:
        /// "version" (it comes with this version), "data" (the app's data
        /// folder: the app makes or keeps it), or "leave". Can be repeated
        #[arg(long = "place", value_name = "NAME=WHERE", value_parser = parse_place)]
        places: Vec<(String, Place)>,
        /// Its GitHub repository, for updates
        #[arg(long)]
        source: Option<String>,
        /// Which of a release's files is the app's, with * for the version
        /// (e.g. "foo-*-x86_64.AppImage")
        #[arg(long)]
        pattern: Option<String>,
        /// Move it into the library (otherwise, as Preferences say)
        #[arg(long = "move", conflicts_with = "copy")]
        move_: bool,
        /// Copy it into the library (otherwise, as Preferences say)
        #[arg(long)]
        copy: bool,
    },
    /// Check apps (with none given, every one that can be) for a newer
    /// release, without installing it
    Check { apps: Vec<String> },
    /// Show the library's settings, or an app's details and options
    Show { app: Option<String> },
    /// Change one of the library's settings, or one of an app's options
    #[command(after_help = SETTINGS_HELP)]
    Set {
        /// [APP] SETTING VALUE
        #[arg(num_args = 2..=3, required = true, allow_hyphen_values = true, value_names = ["APP", "SETTING", "VALUE"])]
        args: Vec<String>,
    },
    /// Start an app, as its Launch button does
    Launch {
        app: String,
        /// Passed on to the app, right after its program
        #[arg(last = true)]
        args: Vec<String>,
        /// The same, as handed on (see `prepare`)
        #[arg(long = "arg", hide = true, allow_hyphen_values = true)]
        handed_on: Vec<String>,
    },
    /// Move an app's folder into another folder (another drive, say), or
    /// back into the library folder
    Move {
        app: String,
        #[arg(required_unless_present = "library")]
        folder: Option<PathBuf>,
        /// Back into the library folder
        #[arg(long, conflicts_with = "folder")]
        library: bool,
        /// Move it even where programs can't run
        #[arg(long)]
        anyway: bool,
    },
    /// Make another folder the library folder, and move the apps in the
    /// current one there (not those kept elsewhere)
    MoveLibrary {
        folder: PathBuf,
        /// Move them even where programs can't run
        #[arg(long)]
        anyway: bool,
    },
    /// Install the latest release of apps (with none given, every one that
    /// can be checked)
    Update {
        apps: Vec<String>,
        /// Only the apps due by their Auto update setting, saying only what
        /// was installed or went wrong: what the timer that updates apps in
        /// the background runs, every hour
        #[arg(long, conflicts_with = "apps")]
        scheduled: bool,
    },
    /// Compare the library folder with the library: report missing files,
    /// and files in the folder that aren't in the library. Also sets up the
    /// timer that updates apps in the background again, if it's stopped,
    /// and Add to PATH's link, if it's gone
    Rescan {
        /// Add the files that aren't in the library, where they are
        #[arg(long)]
        add: bool,
    },
    /// Print what Entwine finds in files, without adding them
    Inspect {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
}

const SETTINGS_HELP: &str = "\
The library's settings (entwine set SETTING VALUE):
  version-limit    how many versions each app keeps: a number, or none
  auto-update      hourly, daily or off
  when-added       copy or move: what's done with a file added to the library
  make-executable  yes or no: whether new apps' files may run as programs
  layout           list or grid: how the Library shows apps
  add-to-path      yes or no: whether entwine can be typed in a terminal, from
                   any folder (it's linked to from ~/.local/bin)

An app's options (entwine set APP SETTING VALUE):
  version-limit    a number, none, or default (the library's)
  auto-update      hourly, daily, off, or default (the library's)
  executable       yes or no: whether its files may run as programs
  run-in           home, data or version: the folder it runs in
  launch-options   e.g. \"%command% --verbose\" (\"\" for none)
  source           its GitHub repository, for updates (none for none)
  pattern          which of a release's files is its, with * for the version (none for none)
  homepage         a link (none for none)";

/// Whether a command line is a command, not just opening the window.
pub fn has_command(args: &[String]) -> bool {
    Cli::try_parse_from(args).is_ok_and(|cli| cli.command.is_some())
}

/// Check the arguments in the process they were typed into, before they're
/// handed on. Returns the arguments to hand on, or the exit status if
/// there's nothing more to do (help was printed, say).
pub fn prepare() -> Result<Vec<String>, glib::ExitCode> {
    let args: Vec<OsString> = std::env::args_os().collect();
    // Prints help, the version, or what's wrong, and exits.
    let cli = Cli::parse_from(&args);
    let mut args: Vec<String> = match args.into_iter().map(OsString::into_string).collect() {
        Ok(args) => args,
        Err(arg) => {
            eprintln!("Can't use {}: arguments have to be valid UTF-8", arg.to_string_lossy());
            return Err(glib::ExitCode::FAILURE);
        }
    };
    match cli.command {
        // Reads files only, so there's no need to hand it on.
        Some(Command::Inspect { files }) => {
            for path in files {
                println!("{:#?}", inspect::inspect(&path));
            }
            Err(glib::ExitCode::SUCCESS)
        }
        // GLib takes out a "--" before handing arguments on (or doesn't,
        // depending on what follows), so what's passed to the app goes as
        // options it leaves alone.
        Some(Command::Launch { app, args: passed, .. }) if !passed.is_empty() => {
            let mut handed_on = vec![args[0].clone(), "launch".into(), app];
            handed_on.extend(passed.iter().map(|arg| format!("--arg={arg}")));
            Ok(handed_on)
        }
        Some(Command::Remove { app, version: None, yes: false }) => {
            if confirm(&app) {
                args.push("--yes".into());
                Ok(args)
            } else {
                Err(glib::ExitCode::FAILURE)
            }
        }
        _ => Ok(args),
    }
}

/// Ask before removing an app, as its window does.
fn confirm(app: &str) -> bool {
    if !std::io::stdin().is_terminal() {
        eprintln!("Not removing “{app}” without asking: add --yes to remove it");
        return false;
    }
    eprint!("Remove “{app}”? All of its versions, and its data folder, will be moved to the Trash. [y/N] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

/// Carry out a command, in the process Entwine runs in (the window's, if
/// it's open). With no command, open the window.
pub fn run(app: &gio::Application, cmdline: &gio::ApplicationCommandLine, shared: &Shared) -> glib::ExitCode {
    let out = Out(cmdline.clone());
    // Already checked by `prepare`, unless something else started Entwine.
    let cli = match Cli::try_parse_from(cmdline.arguments()) {
        Ok(cli) => cli,
        Err(e) => {
            out.err(&e.to_string());
            return glib::ExitCode::FAILURE;
        }
    };
    let Some(command) = cli.command else {
        // Running without a display (see `main`), for a command: it can't
        // open the window.
        if !app.is::<adw::Application>() {
            out.err("Entwine is busy with a command, without a display; open it again once that's done");
            return glib::ExitCode::FAILURE;
        }
        app.activate();
        return glib::ExitCode::SUCCESS;
    };

    let store = shared.store();
    // First bring the library in step with its folders, as the window
    // does when it opens: so missing files are known, say.
    let installing = store.installing.get() > 0;
    let mut scanned = ops::rescan(&mut store.state.borrow_mut(), installing);
    for note in &scanned.notes {
        out.err(note);
    }

    let mut renamed = None;
    let result = match command {
        // These take a while (copying, downloading), so they carry on
        // without blocking the window; Entwine, and the command line
        // waiting for them, are kept until they're done.
        Command::Add { .. } | Command::Check { .. } | Command::Update { .. } | Command::Move { .. } | Command::MoveLibrary { .. } => {
            let hold = app.hold();
            let shared = shared.clone();
            let cwd = cmdline.cwd();
            glib::spawn_future_local(async move {
                let status = carry_out(&store, command, &out, cwd).await;
                refresh_window(&shared, None, None);
                out.finish(status, &shared);
                drop(hold);
            });
            // Replaced by `finish`'s.
            return glib::ExitCode::SUCCESS;
        }
        Command::List { json } => {
            out.out(&list(&store.state.borrow(), json));
            if !json && !scanned.unknown.is_empty() {
                out.err(&format!("{} (see entwine rescan)", ops::unknown_message(&scanned.unknown)));
            }
            Ok(None)
        }
        Command::Show { app } => {
            let state = store.state.borrow();
            match app.map(|app| find_app(&state, &app)).transpose() {
                Ok(app) => {
                    out.out(&show(&state, app.as_deref()));
                    Ok(None)
                }
                Err(why) => Err(why),
            }
        }
        Command::Launch { app, mut args, handed_on } => {
            args.splice(0..0, handed_on);
            let found = find_app(&store.state.borrow(), &app);
            // Only heard while Entwine runs on: if its window is open.
            let shared = shared.clone();
            let quit_early = move |why: String| {
                if let Some(ctx) = shared.ctx.borrow().as_ref() {
                    ctx.toast(&why);
                }
            };
            found.and_then(|app| ops::launch(&store, &app, &args, quit_early)).map(Some)
        }
        Command::Rescan { add } => {
            let state = &mut store.state.borrow_mut();
            out.out(&rescan_report(state, &scanned, add));
            let mut done = if add && !scanned.unknown.is_empty() {
                let done = ops::add_unknown(state, &scanned.unknown);
                scanned = ops::rescan(state, installing);
                Some(done)
            } else {
                None
            };
            // And the timer: set up, and running, if it should be.
            match crate::schedule::sync(crate::schedule::wanted(state)) {
                Ok(Some(change)) => out.out(&change),
                Ok(None) => {}
                // (Nothing more to say, but that.)
                Err(why) => done.get_or_insert_with(|| ops::Done { message: String::new(), problems: Vec::new() }).problems.push(format!("Couldn't set up updating in the background: {why}")),
            }
            // And the link in ~/.local/bin, if it's wanted.
            match crate::on_path::sync(state.add_to_path) {
                Ok(Some(change)) => out.out(&change),
                Ok(None) => {}
                Err(why) => done.get_or_insert_with(|| ops::Done { message: String::new(), problems: Vec::new() }).problems.push(format!("Add to PATH isn't working: {why}")),
            }
            Ok(done)
        }
        command => change(&mut store.state.borrow_mut(), command, &mut renamed).map(Some),
    };
    let renamed = renamed.as_ref().map(|(old, new): &(String, String)| (old.as_str(), new.as_str()));
    refresh_window(shared, Some(scanned.unknown), renamed);
    match result {
        Ok(None) => glib::ExitCode::SUCCESS,
        Ok(Some(done)) => out.done(Ok(done)),
        Err(why) => out.done(Err(why)),
    }
}

/// If the window is open, show what a command changed there (and the
/// files a rescan found that aren't in the library, if it's new news).
fn refresh_window(shared: &Shared, unknown: Option<Vec<Unknown>>, renamed: Option<(&str, &str)>) {
    let Some(ctx) = shared.ctx.borrow().clone() else { return };
    if let Some(unknown) = unknown {
        ctx.library.show_unknown(unknown);
    }
    app_page::refresh_open(&ctx, renamed);
}

/// Where a command's output goes: the terminal it was typed in, wherever
/// it's carried out.
#[derive(Clone)]
struct Out(gio::ApplicationCommandLine);

impl Out {
    fn out(&self, text: &str) {
        self.0.print_literal(&format!("{text}\n"));
    }

    fn err(&self, text: &str) {
        self.0.printerr_literal(&format!("{text}\n"));
    }

    /// Say how a change went. Returns the exit status for it: a failure if
    /// anything went wrong, even if the change was made.
    fn done(&self, result: Result<ops::Done, String>) -> glib::ExitCode {
        match result {
            Ok(done) => {
                if !done.message.is_empty() {
                    self.out(&done.message);
                }
                for problem in &done.problems {
                    self.err(problem);
                }
                if done.problems.is_empty() { glib::ExitCode::SUCCESS } else { glib::ExitCode::FAILURE }
            }
            Err(why) => {
                self.err(&why);
                glib::ExitCode::FAILURE
            }
        }
    }

    /// For a command that took a while: end it, with its exit status.
    fn finish(&self, status: glib::ExitCode, shared: &Shared) {
        self.0.set_exit_code(status);
        // Typed into this process: its own exit status, once it ends.
        if !self.0.is_remote() {
            shared.exit.set(Some(status));
        }
        self.0.done();
    }

    /// Hears how a long command is going, and prints a line (after
    /// `prefix`) each time that changes: for every tenth, not every
    /// percent, which would make a long log.
    fn progress(&self, prefix: String) -> impl Fn(&str) {
        let last = std::cell::RefCell::new(String::new());
        let out = self.clone();
        move |status: &str| {
            // What it says apart from its percentage, and which tenth that's in.
            let words: String = status.chars().filter(|c| !c.is_ascii_digit() && *c != '%').collect();
            let digits: String = status.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
            let key = format!("{words}{}", digits.parse::<u32>().map_or(0, |percent| percent / 10));
            if *last.borrow() != key {
                out.err(&format!("{prefix}{status}"));
                last.replace(key);
            }
        }
    }
}

/// Carry out a command that takes a while. `cwd`: the folder it was typed
/// in, which a file it names is in (this process may be elsewhere).
async fn carry_out(store: &ops::Store, command: Command, out: &Out, cwd: Option<PathBuf>) -> glib::ExitCode {
    match command {
        Command::Add { path, to, name, version, program, places, source, pattern, move_, copy } => {
            let path = cwd.map_or_else(|| path.clone(), |cwd| cwd.join(&path));
            let action = match (move_, copy) {
                (true, _) => Some(DropAction::Move),
                (_, true) => Some(DropAction::Copy),
                _ => None,
            };
            let choices = ops::AddChoices { program, name, version, source_url: source, asset_pattern: pattern, places, action, ..Default::default() };
            out.done(add(store, &path, to, choices, out).await)
        }
        Command::Check { apps } => check(store, &apps, out).await,
        Command::Move { app, folder, library, anyway } => {
            let app = match find_app(&store.state.borrow(), &app) {
                Ok(app) => app,
                Err(why) => return out.done(Err(why)),
            };
            let to = match (library, folder) {
                (true, _) | (_, None) => store.state.borrow().overridable.install_location.clone(),
                (false, Some(folder)) => absolute(cwd, folder),
            };
            out.done(move_apps(store, Some(&app), &to, anyway, out).await)
        }
        Command::MoveLibrary { folder, anyway } => {
            let to = absolute(cwd, folder);
            let done = move_apps(store, None, &to, anyway, out).await;
            out.done(done)
        }
        Command::Update { scheduled: true, .. } => scheduled_update(store, out).await,
        Command::Update { apps, .. } => update(store, &apps, out).await,
        _ => unreachable!("only commands that take a while"),
    }
}

async fn add(store: &ops::Store, path: &std::path::Path, to: Option<String>, mut choices: ops::AddChoices, out: &Out) -> Result<ops::Done, String> {
    if let Some(app) = to {
        choices.target = Target::VersionOf(find_app(&store.state.borrow(), &app)?);
    }
    let ops::AddPlan { addition, info, plan, items, action } = ops::plan_add(&store.state.borrow(), path, choices)?;
    let (outcome, done) = ops::install(store, &info, plan, &items, action, out.progress(String::new())).await?;
    if action == DropAction::Move {
        addition.tidy_up();
    }
    match outcome {
        Outcome::NewExecutable | Outcome::Active | Outcome::NotActive { .. } | Outcome::AlreadyKnown => Ok(done),
        _ => Err(done.message),
    }
}

/// The apps to check for updates: those named, or every one that can be.
fn checkable(state: &State, typed: &[String]) -> Result<Vec<String>, String> {
    if typed.is_empty() {
        let names: Vec<String> =
            state.executables.iter().filter(|exe| releases::Source::of(exe).is_ok()).map(|exe| exe.display_name.clone()).collect();
        if names.is_empty() {
            return Err("No app in the library can be checked for updates: only apps released on GitHub can".into());
        }
        return Ok(names);
    }
    typed
        .iter()
        .map(|typed| {
            let name = find_app(state, typed)?;
            match state.app(&name).map(releases::Source::of) {
                Some(Err(why)) => Err(format!("“{name}” can't be checked for updates: {}", lowercase_first(why))),
                _ => Ok(name),
            }
        })
        .collect()
}

async fn check(store: &ops::Store, apps: &[String], out: &Out) -> glib::ExitCode {
    let names = match checkable(&store.state.borrow(), apps) {
        Ok(names) => names,
        Err(why) => return out.done(Err(why)),
    };
    let mut status = glib::ExitCode::SUCCESS;
    for name in names {
        match ops::check_update(store, &name).await {
            Ok(Found::UpToDate(version)) => out.out(&format!("{name}: up to date ({version} is the latest release)")),
            Ok(Found::Newer(release)) => {
                let state = store.state.borrow();
                let exe = state.app(&name);
                let running = exe.and_then(|exe| exe.active()).map(|v| format!(" ({} now)", v.version_name)).unwrap_or_default();
                let blocked = exe.and_then(|exe| state.update_blocked(exe)).map(|why| format!(", but can't be installed: {why}"));
                out.out(&format!("{name}: {} is available{running}{}", release.version, blocked.unwrap_or_default()));
            }
            Err(why) => {
                out.err(&format!("{name}: couldn't check: {why}"));
                status = glib::ExitCode::FAILURE;
            }
        }
    }
    status
}

async fn update(store: &ops::Store, apps: &[String], out: &Out) -> glib::ExitCode {
    let names = match checkable(&store.state.borrow(), apps) {
        Ok(names) => names,
        Err(why) => return out.done(Err(why)),
    };
    let mut status = glib::ExitCode::SUCCESS;
    for name in names {
        let result = ops::update(store, &name, out.progress(format!("{name}: "))).await;
        if out.done(result.map(|(done, _)| done).map_err(|why| format!("{name}: {why}"))) != glib::ExitCode::SUCCESS {
            status = glib::ExitCode::FAILURE;
        }
    }
    status
}

/// A folder typed on the command line, as a full path: `cwd` is the
/// folder it was typed in. Without `..` and links, so it's the same path
/// the library has, if it's one of its folders.
fn absolute(cwd: Option<PathBuf>, folder: PathBuf) -> PathBuf {
    let folder = cwd.map_or_else(|| folder.clone(), |cwd| cwd.join(&folder));
    std::fs::canonicalize(&folder).unwrap_or(folder)
}

/// Move an app (or, with `None`, the library) into `to`, as its window
/// does, but without asking: `anyway` says to move to where programs can't
/// run. Ctrl+C cancels it, if this is the process it was typed into.
async fn move_apps(store: &ops::Store, app: Option<&str>, to: &std::path::Path, anyway: bool, out: &Out) -> Result<ops::Done, String> {
    let names: Vec<String> = match app {
        Some(app) => vec![app.to_string()],
        None => {
            let state = store.state.borrow();
            state.executables.iter().filter(|exe| exe.overridable.install_location.is_none()).map(|exe| exe.display_name.clone()).collect()
        }
    };
    let already = match app {
        Some(app) => store.state.borrow().location_of(app) == to,
        None => store.state.borrow().overridable.install_location == to,
    };
    if !already && !names.is_empty() {
        match ops::check_move(store, &names, to) {
            Err(cant) => return Err(cant.why),
            Ok(Some(warning)) if !anyway => return Err(format!("{warning} To move there all the same, add --anyway.")),
            Ok(_) => {}
        }
    }
    let cancel = gio::Cancellable::new();
    let interrupt = (!out.0.is_remote()).then(|| Interrupt::cancels(&cancel));
    let progress = out.progress(String::new());
    let status = |status: ops::MoveStatus| match status {
        ops::MoveStatus::Copying { fraction, step, .. } if step.is_empty() => progress(&format!("Copying… {:.0}%", fraction * 100.0)),
        ops::MoveStatus::Copying { fraction, step, .. } => progress(&format!("Copying {step}… {:.0}%", fraction * 100.0)),
        ops::MoveStatus::Deleting => progress("Deleting the original…"),
    };
    let result = match app {
        Some(app) => ops::move_app(store, app, to, status, &cancel).await.map_err(|failed| failed.message(app)),
        None => ops::move_library(store, to, status, &cancel).await,
    };
    drop(interrupt);
    // A folder that already has apps in it: say so (see `rescan`).
    if app.is_none() && result.is_ok() {
        let scanned = ops::rescan(&mut store.state.borrow_mut(), false);
        if !scanned.unknown.is_empty() {
            out.err(&format!("{} (see entwine rescan)", ops::unknown_message(&scanned.unknown)));
        }
    }
    result
}

/// While it exists, Ctrl+C cancels something (a move) instead of ending
/// Entwine at once, which would leave a half-made copy behind. Ctrl+C
/// works as usual again once it's dropped.
struct Interrupt(Option<glib::SourceId>);

/// Set by Ctrl+C, while an `Interrupt` is waiting for it. (A signal handler
/// can do little else safely.)
static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn interrupted(_: libc::c_int) {
    INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

impl Interrupt {
    fn cancels(cancel: &gio::Cancellable) -> Interrupt {
        INTERRUPTED.store(false, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: the handler only stores to an atomic, which is safe in a
        // signal handler.
        unsafe { libc::signal(libc::SIGINT, interrupted as *const () as libc::sighandler_t) };
        let watch = glib::timeout_add_local(std::time::Duration::from_millis(100), glib::clone!(#[strong] cancel, move || {
            if INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) {
                cancel.cancel();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        }));
        Interrupt(Some(watch))
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        // SAFETY: back to what Ctrl+C does by default.
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
        // Gone already, if it fired.
        if let Some(watch) = self.0.take()
            && !INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed)
        {
            watch.remove();
        }
    }
}

/// A setting typed as `entwine set [APP] SETTING VALUE` (see `SETTINGS_HELP`).
fn parse_setting(setting: &str, value: &str, for_app: bool) -> Result<ops::Setting, String> {
    use ops::Setting;
    let wrong = |expected: &str| format!("“{value}” isn't a {setting}: it's {expected}");
    let yes_no = || match value {
        "yes" | "on" | "true" => Ok(true),
        "no" | "off" | "false" => Ok(false),
        _ => Err(wrong("yes or no")),
    };
    let none_or = || (!matches!(value, "none" | "")).then(|| value.to_string());
    let default = for_app && value == "default";
    Ok(match setting {
        "version-limit" => Setting::VersionLimit(match value {
            _ if default => None,
            "none" | "unlimited" => Some(VersionLimit::Unlimited),
            _ => match value.parse::<u32>() {
                Ok(n) if n > 0 => Some(VersionLimit::Keep(n)),
                _ => return Err(wrong(if for_app { "a number, none or default" } else { "a number or none" })),
            },
        }),
        "auto-update" => Setting::AutoUpdate(match value {
            _ if default => None,
            _ => Some(UpdateStrategy::ALL.into_iter().find(|s| format!("{s:?}").to_lowercase() == value).ok_or_else(|| {
                wrong(if for_app { "hourly, daily, off or default" } else { "hourly, daily or off" })
            })?),
        }),
        "when-added" => Setting::DropAction(match value {
            "copy" => DropAction::Copy,
            "move" => DropAction::Move,
            _ => return Err(wrong("copy or move")),
        }),
        "make-executable" => Setting::MakeExecutable(yes_no()?),
        "add-to-path" => Setting::AddToPath(yes_no()?),
        "layout" => Setting::LibraryLayout(match value {
            "list" => LibraryLayout::List,
            "grid" => LibraryLayout::Grid,
            _ => return Err(wrong("list or grid")),
        }),
        "executable" => Setting::Executable(yes_no()?),
        "run-in" => Setting::RunIn(match value {
            "home" => RunIn::Home,
            "data" => RunIn::Data,
            "version" => RunIn::Version,
            _ => return Err(wrong("home, data or version")),
        }),
        "launch-options" => Setting::LaunchOptions(value.trim().to_string()),
        "source" => Setting::Source(none_or()),
        "pattern" => Setting::Pattern(none_or()),
        "homepage" => Setting::Homepage(none_or()),
        _ => return Err(format!("There's no setting “{setting}” (see entwine set --help)")),
    })
}

/// The timer that updates apps in the background, as systemd has it now:
/// whether it's working, what it runs, and how its last run went.
fn background(state: &State) -> String {
    use crate::schedule;
    let wanted = schedule::wanted(state);
    let status = schedule::status();
    let mut lines = vec![format!("Updating in the background: {}", lowercase_first(&status.summary(wanted)))];
    if status.problem(wanted).is_some() {
        lines.push("  Fix it with: entwine rescan (or by opening Entwine)".into());
    }
    if let Some(program) = &status.program {
        lines.push(format!("  Runs:     {}", crate::widgets::home_relative(program)));
    }
    if let Some((how, output)) = status.last_run() {
        lines.push(format!("  Last run: {how}"));
        lines.extend(output.iter().map(|line| format!("            {line}")));
    }
    lines.join("\n")
}

/// Add to PATH: whether `entwine` can be typed in a terminal, and if not,
/// why not.
fn terminal(state: &State) -> String {
    let status = crate::on_path::status();
    let mut lines = vec![format!("  {}", status.summary(state.add_to_path))];
    if status.fixable(state.add_to_path) {
        lines.push("  Fix it with: entwine rescan (or by opening Entwine)".into());
    }
    lines.join("\n")
}

/// The library's settings, or (`app`) an app's details and options.
fn show(state: &State, app: Option<&str>) -> String {
    let home = |path: &std::path::Path| crate::widgets::home_relative(path);
    let Some(exe) = app.and_then(|app| state.app(app)) else {
        let o = &state.overridable;
        return [
            format!("Library folder:   {}", home(&o.install_location)),
            format!("Apps:             {}", state.executables.len()),
            format!("version-limit:    {}", o.version_limit.label().to_lowercase()),
            format!("auto-update:      {}", o.update_strategy.label().to_lowercase()),
            format!("when-added:       {:?}", state.drop_action).to_lowercase(),
            format!("make-executable:  {}", if state.make_executable { "yes" } else { "no" }),
            format!("layout:           {:?}", state.library_layout).to_lowercase(),
            format!("add-to-path:      {}", if state.add_to_path { "yes" } else { "no" }),
            terminal(state),
            background(state),
        ]
        .join("\n");
    };
    let name = &exe.display_name;
    let own = |value: Option<String>, default: String| value.unwrap_or_else(|| format!("default ({default})"));
    let mut lines = vec![format!("{name}, {}", exe.kind.in_sentence())];
    if let Some(folder) = state.app_folder(name) {
        lines.push(format!("Folder:           {}", home(&folder)));
    }
    lines.push("Versions:".into());
    let active = exe.active().map(|v| v.version_name.clone());
    for v in exe.versions.iter().rev() {
        let mut notes = Vec::new();
        if active.as_ref() == Some(&v.version_name) {
            notes.push("runs");
        }
        if exe.pinned_version.as_ref() == Some(&v.version_name) {
            notes.push("pinned");
        }
        if v.missing {
            notes.push("missing");
        }
        let notes = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join(", ")) };
        lines.push(format!("  {}{notes}  {}", v.version_name, v.file_name));
    }
    let o = &exe.overridable;
    let g = &state.overridable;
    lines.extend([
        format!("version-limit:    {}", own(o.version_limit.map(|l| l.label().to_lowercase()), g.version_limit.label().to_lowercase())),
        format!("auto-update:      {}", own(o.update_strategy.map(|s| s.label().to_lowercase()), g.update_strategy.label().to_lowercase())),
        format!("executable:       {}", if exe.executable { "yes" } else { "no" }),
        format!("run-in:           {:?}", exe.run_in).to_lowercase(),
        format!("launch-options:   {}", if exe.launch_options.is_empty() { "none" } else { &exe.launch_options }),
        format!("source:           {}", exe.source_url.as_deref().unwrap_or("none")),
        format!("pattern:          {}", exe.asset_pattern.as_deref().unwrap_or("none")),
        format!("homepage:         {}", exe.homepage_url.as_deref().unwrap_or("none")),
    ]);
    if let Some(app_id) = &exe.app_id {
        lines.push(format!("App ID:           {app_id}"));
    }
    if let Err(why) = ops::launch_command(state, exe, &[]) {
        lines.push(format!("Can't launch:     {why}"));
    }
    if let Some(when) = &exe.last_checked {
        lines.push(format!("Last checked:     {when}"));
    }
    if let Some(why) = state.update_blocked(exe) {
        lines.push(format!("Can't update:     {why}"));
    }
    lines.join("\n")
}

/// "It doesn't…" → "it doesn't…", for the middle of a sentence.
fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_lowercase().chain(chars).collect()).unwrap_or_default()
}

/// What the timer runs (see `schedule`): update the apps that are due,
/// saying only what was installed, or what went wrong. Each update
/// installed gets a notification too.
async fn scheduled_update(store: &ops::Store, out: &Out) -> glib::ExitCode {
    let names: Vec<String> = {
        let state = store.state.borrow();
        state.executables.iter().filter(|exe| ops::due(&state, exe)).map(|exe| exe.display_name.clone()).collect()
    };
    let mut status = glib::ExitCode::SUCCESS;
    for name in names {
        match ops::update(store, &name, |_| {}).await {
            Ok((done, Some(version))) => {
                // Said already, unless a pinned version still runs.
                let body = if done.message.starts_with("Updated") { String::new() } else { done.message.clone() };
                crate::schedule::notify(&format!("{name} {version} installed"), &body).await;
                if out.done(Ok(done)) != glib::ExitCode::SUCCESS {
                    status = glib::ExitCode::FAILURE;
                }
            }
            Ok((_, None)) => {}
            Err(why) => {
                out.err(&format!("{name}: {why}"));
                status = glib::ExitCode::FAILURE;
            }
        }
    }
    status
}

/// For `--place NAME=WHERE`.
fn parse_place(arg: &str) -> Result<(String, Place), String> {
    let (name, place) = arg.rsplit_once('=').ok_or("Give it as NAME=WHERE, e.g. storage=data")?;
    let place = match place {
        "version" => Place::Version,
        "data" => Place::Data,
        "leave" => Place::Leave,
        _ => return Err(format!("“{place}” isn't a place: it's version, data or leave")),
    };
    Ok((name.to_string(), place))
}

/// What a rescan found: each missing version, and each file that isn't in
/// the library (`adding`: which are about to be added).
fn rescan_report(state: &State, scanned: &ops::Scanned, adding: bool) -> String {
    let mut lines = vec!["Library folder checked".to_string()];
    for (app, version) in &scanned.missing {
        lines.push(format!("Missing: {app} {version} (its file isn't in its folder)"));
    }
    for found in &scanned.unknown {
        let path = state.version_folder(&found.app, &found.version).map(|folder| folder.join(CORE).join(&found.file));
        let path = path.map_or_else(|| found.file.clone(), |path| path.display().to_string());
        lines.push(format!("Not in the library: {path}"));
    }
    if !scanned.unknown.is_empty() && !adding {
        lines.push("Add them where they are with: entwine rescan --add".into());
    }
    lines.join("\n")
}

/// Carry out a command that changes the library. `renamed` hears of an
/// app that's renamed (from, to).
fn change(state: &mut State, command: Command, renamed: &mut Option<(String, String)>) -> Result<ops::Done, String> {
    match command {
        Command::Remove { app, version, .. } => {
            let app = find_app(state, &app)?;
            match version {
                Some(version) => ops::remove_version(state, &app, &version),
                None => ops::remove_app(state, &app),
            }
        }
        Command::Rename { app, new_name } => {
            let app = find_app(state, &app)?;
            let (new, done) = ops::rename_app(state, &app, &new_name)?;
            *renamed = Some((app, new));
            Ok(done)
        }
        Command::Pin { app, version } => ops::pin(state, &find_app(state, &app)?, Some(&version)),
        Command::Unpin { app } => ops::pin(state, &find_app(state, &app)?, None),
        Command::Set { args } => {
            let (app, setting, value) = match &args[..] {
                [setting, value] => (None, setting, value),
                [app, setting, value] => (Some(find_app(state, app)?), setting, value),
                _ => unreachable!("clap takes 2 or 3"),
            };
            const LIBRARY_ONLY: [&str; 3] = ["when-added", "make-executable", "layout"];
            const APP_ONLY: [&str; 6] = ["executable", "run-in", "launch-options", "source", "pattern", "homepage"];
            if app.is_some() && LIBRARY_ONLY.contains(&setting.as_str()) {
                return Err(format!("“{setting}” is the library's setting, for every app: leave out the app"));
            }
            if app.is_none() && APP_ONLY.contains(&setting.as_str()) {
                return Err(format!("“{setting}” is an app's option: say which app, as in entwine set APP {setting} {value}"));
            }
            let setting = parse_setting(setting, value, app.is_some())?;
            ops::set(state, app.as_deref(), setting)
        }
        _ => unreachable!("handled before"),
    }
}

/// The app with the name typed, or else the one whose name differs from
/// it only in case, if just one does.
fn find_app(state: &State, typed: &str) -> Result<String, String> {
    if let Some(exe) = state.app(typed) {
        return Ok(exe.display_name.clone());
    }
    let lower = typed.to_lowercase();
    let mut close = state.executables.iter().filter(|exe| exe.display_name.to_lowercase() == lower);
    match (close.next(), close.next()) {
        (Some(exe), None) => Ok(exe.display_name.clone()),
        _ => Err(format!("“{typed}” isn't in the library (see entwine list)")),
    }
}

/// One line per app: its name, the version that runs, how many it has,
/// and whether any are missing. As JSON: each app's entry in
/// `entwine.json`, with `"missing": true` on versions whose file is gone.
fn list(state: &State, json: bool) -> String {
    if json {
        let mut apps = serde_json::to_value(&state.executables).unwrap_or_default();
        for (exe, app) in state.executables.iter().zip(apps.as_array_mut().into_iter().flatten()) {
            let versions = app.get_mut("versions").and_then(|v| v.as_array_mut()).into_iter().flatten();
            for (version, entry) in exe.versions.iter().zip(versions) {
                if version.missing
                    && let Some(entry) = entry.as_object_mut()
                {
                    entry.insert("missing".into(), true.into());
                }
            }
        }
        return serde_json::to_string_pretty(&apps).unwrap_or_default();
    }
    if state.executables.is_empty() {
        return "The library is empty".into();
    }
    let width = state.executables.iter().map(|exe| exe.display_name.chars().count()).max().unwrap_or(0);
    let lines: Vec<String> = state
        .executables
        .iter()
        .map(|exe| {
            let mut notes = vec![exe.kind.label().to_string()];
            if exe.versions.len() > 1 {
                notes.push(format!("{} versions", exe.versions.len()));
            }
            if exe.pinned_version.is_some() {
                notes.push("pinned".into());
            }
            let unavailable = exe.overridable.install_location.as_ref().is_some_and(|location| !location.is_dir());
            let missing = exe.versions.iter().filter(|v| v.missing).count();
            if unavailable {
                notes.push("unavailable: its folder isn't there".into());
            } else if missing == exe.versions.len() {
                notes.push("missing".into());
            } else if missing > 0 {
                notes.push(format!("{missing} missing"));
            }
            let active = exe.active().map(|v| v.version_name.as_str()).unwrap_or("-");
            let pad = width - exe.display_name.chars().count();
            format!("{}{}  {active}  ({})", exe.display_name, " ".repeat(pad), notes.join(", "))
        })
        .collect();
    lines.join("\n")
}
