//! Where a command's output goes (the terminal it was typed in), and
//! Ctrl+C there, which cancels what it's doing.

use super::*;

/// Where a command's output goes: the terminal it was typed in, wherever
/// it's carried out.
#[derive(Clone)]
pub(super) struct Out(pub(super) gio::ApplicationCommandLine);

impl Out {
    pub(super) fn out(&self, text: &str) {
        self.0.print_literal(&format!("{text}\n"));
    }

    pub(super) fn err(&self, text: &str) {
        self.0.printerr_literal(&format!("{text}\n"));
    }

    /// Say how a change went. Returns the exit status for it: a failure if
    /// anything went wrong, even if the change was made.
    pub(super) fn done(&self, result: Result<ops::Done, String>) -> glib::ExitCode {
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
    pub(super) fn finish(&self, status: glib::ExitCode, shared: &Shared) {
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
    pub(super) fn progress(&self, prefix: String) -> impl Fn(&str) {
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

/// While it exists, Ctrl+C cancels something (a move) instead of ending
/// Entwine at once, which would leave a half-made copy behind. Ctrl+C
/// works as usual again once it's dropped.
pub(super) struct Interrupt(Option<glib::SourceId>);

/// Set by Ctrl+C, while an `Interrupt` is waiting for it. (A signal handler
/// can do little else safely.)
static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn interrupted(_: libc::c_int) {
    INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

impl Interrupt {
    pub(super) fn cancels(cancel: &gio::Cancellable) -> Interrupt {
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
