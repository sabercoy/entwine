//! Launch options: how an app's program is started, the way Steam does it.
//!
//! - Empty: the program on its own.
//! - Without `%command%`: arguments added after the program
//!   (`--port 6333 --verbose`).
//! - With `%command%`: the whole command, with `%command%` where the
//!   program goes (`MANGOHUD=1 gamemoderun %command% --fullscreen`).
//!
//! Anything but empty is run by `sh`, so it's read as in a terminal:
//! quotes, `NAME=value` before the command, `$VARIABLES`, `~`, `&&`.
//! Two more variables name the app's folders (see `Folders`), for a
//! program told where to keep its files:
//! `APP_FOLDER_PATH="$ENTWINE_DATA_FOLDER" %command%`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use gtk::glib;

use crate::state::{App, State};

/// Where the program goes in a whole command.
pub const PLACEHOLDER: &str = "%command%";

/// The variable for the app's data folder, shared by its versions.
pub const DATA_FOLDER: &str = "ENTWINE_DATA_FOLDER";
/// The variable for the running version's folder: its program and the
/// files that came with it.
pub const VERSION_FOLDER: &str = "ENTWINE_VERSION_FOLDER";

/// What an AppImage's runtime tells the program it runs: the folder it's
/// in. An unpacked AppImage's `AppRun` looks for its files there.
pub const APPDIR: &str = "APPDIR";

/// An app's folders, as its launch options can name them (`DATA_FOLDER`,
/// `VERSION_FOLDER`), and as an unpacked AppImage is told (`APPDIR`).
pub struct Folders {
    pub data: PathBuf,
    pub version: PathBuf,
    /// The version is an unpacked AppImage (see `Version::unpacked`): its
    /// folder, which it's told is its `APPDIR`.
    pub appdir: Option<PathBuf>,
}

impl Folders {
    /// The folders of an app's active version. `None` if it has none, or
    /// its folder names aren't safe to use.
    pub fn of(state: &State, app: &App) -> Option<Folders> {
        let version = app.active()?;
        let core = state.core_folder(&app.name, &version.version_name)?;
        Some(Folders { data: state.data_folder(&app.name)?, appdir: version.unpacked.then(|| core.clone()), version: core })
    }

    /// The command that starts `program` with `args`, with `APPDIR` set
    /// for an unpacked AppImage (by `env`), as words.
    pub fn program_words(&self, program: &Path, args: &[String]) -> Vec<OsString> {
        let mut words: Vec<OsString> = Vec::new();
        if let Some(appdir) = &self.appdir {
            let mut set = OsString::from(format!("{APPDIR}="));
            set.push(appdir);
            words.extend(["/usr/bin/env".into(), set]);
        }
        words.push(program.into());
        words.extend(args.iter().map(Into::into));
        words
    }

    /// `script` (run by `sh`), with the variables `options` uses set first.
    /// They're the script's own, not handed on to the program unless the
    /// options do (`NAME="$ENTWINE_DATA_FOLDER" %command%`). Options that
    /// use neither leave `script` as it is. An unpacked AppImage's
    /// `APPDIR` is handed on (exported) whatever the options.
    pub fn set_in(&self, options: &str, script: String) -> String {
        let quote = |folder: &Path| glib::shell_quote(folder).to_string_lossy().into_owned();
        let mut set: Vec<String> = [(DATA_FOLDER, &self.data), (VERSION_FOLDER, &self.version)]
            .into_iter()
            .filter(|(name, _)| options.contains(name))
            .map(|(name, folder)| format!("{name}={}", quote(folder)))
            .collect();
        if let Some(appdir) = &self.appdir {
            set.push(format!("export {APPDIR}={}", quote(appdir)));
        }
        match set.is_empty() {
            true => script,
            false => format!("{}; {script}", set.join("; ")),
        }
    }

    /// Make the data folder if `options` use it: it's otherwise made only
    /// when it's first needed, and a program told to keep its files there
    /// may expect it to be there.
    pub fn make_data_folder(&self, options: &str) -> std::io::Result<()> {
        match options.contains(DATA_FOLDER) {
            true => std::fs::create_dir_all(&self.data),
            false => Ok(()),
        }
    }
}

/// The command that starts `program` with these launch options: the
/// program itself, or `sh -c <the command>`. `args` go right after the
/// program (where `%command%` is). `Err` says what's wrong with the
/// options, for what can be told before running them: an unclosed quote,
/// say. (Anything else `sh` finds wrong shows when it runs.) `folders`:
/// what the options' variables name.
pub fn command(options: &str, program: &Path, args: &[String], folders: &Folders) -> Result<Vec<OsString>, String> {
    let options = options.trim();
    if options.is_empty() {
        return Ok(folders.program_words(program, args));
    }
    // Quoted, so a path with spaces (`My Photo Editor`) stays one word, and
    // so do the arguments.
    let quote = |word: &std::ffi::OsStr| glib::shell_quote(word).to_string_lossy().into_owned();
    let program = std::iter::once(quote(program.as_os_str())).chain(args.iter().map(|arg| quote(arg.as_ref()))).collect::<Vec<_>>().join(" ");
    let script = if options.contains(PLACEHOLDER) {
        options.replace(PLACEHOLDER, &program)
    } else {
        format!("{program} {options}")
    };
    // GLib reads quotes as `sh` does, so it can catch these as they're typed.
    if glib::shell_parse_argv(&script).is_err() {
        return Err("A quote isn't closed, or it ends with “\\”".into());
    }
    Ok(vec!["/bin/sh".into(), "-c".into(), folders.set_in(options, script).into()])
}

/// What's wrong with these launch options, if anything (see `command`).
pub fn check(options: &str) -> Result<(), String> {
    let folders = Folders { data: "data".into(), version: "version".into(), appdir: None };
    command(options, Path::new("program"), &[], &folders).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders() -> Folders {
        Folders { data: "/games/My Game/data".into(), version: "/games/My Game/versions/1.0/core".into(), appdir: None }
    }

    /// Run the command for `options` and `program`, and return what it printed.
    fn run(options: &str, program: &str) -> String {
        let command = command(options, Path::new(program), &[], &folders()).unwrap();
        let output = std::process::Command::new(&command[0]).args(&command[1..]).output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn options_are_read_as_steam_does() {
        assert_eq!(command("", Path::new("/a b/app"), &[], &folders()).unwrap(), ["/a b/app"], "none: just the program");
        assert_eq!(command("  ", Path::new("/a b/app"), &[], &folders()).unwrap(), ["/a b/app"]);
        assert_eq!(command("--port 6333", Path::new("/a b/app"), &[], &folders()).unwrap(), ["/bin/sh", "-c", "'/a b/app' --port 6333"]);
        assert_eq!(
            command("MANGOHUD=1 gamemoderun %command% -f", Path::new("/a b/app"), &[], &folders()).unwrap(),
            ["/bin/sh", "-c", "MANGOHUD=1 gamemoderun '/a b/app' -f"]
        );
        let args = ["it's".to_string(), "--flag".into()];
        assert_eq!(command("", Path::new("/app"), &args, &folders()).unwrap(), ["/app", "it's", "--flag"], "arguments after the program");
        assert_eq!(
            command("%command% -f", Path::new("/a b/app"), &args, &folders()).unwrap(),
            ["/bin/sh", "-c", "'/a b/app' 'it'\\''s' '--flag' -f"],
            "arguments right after it, quoted"
        );
        assert!(check("--name \"unclosed").is_err());
        assert!(check("--trailing \\").is_err());
        assert!(check("%command% --name \"My Server\" && echo done").is_ok());
    }

    #[test]
    fn options_run_as_in_a_terminal() {
        assert_eq!(run("one \"two three\"", "/bin/echo"), "one two three\n", "arguments, quoted as in sh");
        assert_eq!(run("GREETING=hi %command% -c 'echo $GREETING'", "/bin/sh"), "hi\n", "variables before the command");
        assert_eq!(run("%command% a && echo b", "/bin/echo"), "a\nb\n", "a whole command");
    }

    #[test]
    fn options_can_name_the_apps_folders() {
        assert_eq!(
            command("SAVES=\"$ENTWINE_DATA_FOLDER\" %command%", Path::new("/app"), &[], &folders()).unwrap(),
            ["/bin/sh", "-c", "ENTWINE_DATA_FOLDER='/games/My Game/data'; SAVES=\"$ENTWINE_DATA_FOLDER\" '/app'"],
            "only those it uses"
        );
        assert_eq!(command("--fast", Path::new("/app"), &[], &folders()).unwrap(), ["/bin/sh", "-c", "'/app' --fast"]);
        assert_eq!(run("%command% \"$ENTWINE_DATA_FOLDER\" \"$ENTWINE_VERSION_FOLDER\"", "/bin/echo"), "/games/My Game/data /games/My Game/versions/1.0/core\n");
        assert_eq!(run("%command% -c 'echo \"[$ENTWINE_DATA_FOLDER]\"'", "/bin/sh"), "[]\n", "not handed on unless asked");
    }

    #[test]
    fn an_unpacked_appimage_is_told_its_folder() {
        let unpacked = Folders { appdir: Some("/games/My Game/versions/1.0/core".into()), ..folders() };
        let program = Path::new("/games/My Game/versions/1.0/core/AppRun");
        assert_eq!(
            command("", program, &["-v".into()], &unpacked).unwrap(),
            ["/usr/bin/env", "APPDIR=/games/My Game/versions/1.0/core", "/games/My Game/versions/1.0/core/AppRun", "-v"]
        );
        let output = |options: &str| {
            let command = command(options, Path::new("/bin/sh"), &[], &unpacked).unwrap();
            String::from_utf8(std::process::Command::new(&command[0]).args(&command[1..]).output().unwrap().stdout).unwrap()
        };
        assert_eq!(output("-c 'echo \"$APPDIR\"'"), "/games/My Game/versions/1.0/core\n", "with launch options too");
        assert_eq!(output("X=1 %command% -c 'echo \"$APPDIR\"'"), "/games/My Game/versions/1.0/core\n");
    }
}
