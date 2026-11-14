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

use std::ffi::OsString;
use std::path::Path;

use gtk::glib;

/// Where the program goes in a whole command.
pub const PLACEHOLDER: &str = "%command%";

/// The command that starts `program` with these launch options: the
/// program itself, or `sh -c <the command>`. `args` go right after the
/// program (where `%command%` is). `Err` says what's wrong with the
/// options, for what can be told before running them: an unclosed quote,
/// say. (Anything else `sh` finds wrong shows when it runs.)
pub fn command(options: &str, program: &Path, args: &[String]) -> Result<Vec<OsString>, String> {
    let options = options.trim();
    if options.is_empty() {
        let mut command = vec![program.into()];
        command.extend(args.iter().map(Into::into));
        return Ok(command);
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
    Ok(vec!["/bin/sh".into(), "-c".into(), script.into()])
}

/// What's wrong with these launch options, if anything (see `command`).
pub fn check(options: &str) -> Result<(), String> {
    command(options, Path::new("program"), &[]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run the command for `options` and `program`, and return what it printed.
    fn run(options: &str, program: &str) -> String {
        let command = command(options, Path::new(program), &[]).unwrap();
        let output = std::process::Command::new(&command[0]).args(&command[1..]).output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn options_are_read_as_steam_does() {
        assert_eq!(command("", Path::new("/a b/app"), &[]).unwrap(), ["/a b/app"], "none: just the program");
        assert_eq!(command("  ", Path::new("/a b/app"), &[]).unwrap(), ["/a b/app"]);
        assert_eq!(command("--port 6333", Path::new("/a b/app"), &[]).unwrap(), ["/bin/sh", "-c", "'/a b/app' --port 6333"]);
        assert_eq!(
            command("MANGOHUD=1 gamemoderun %command% -f", Path::new("/a b/app"), &[]).unwrap(),
            ["/bin/sh", "-c", "MANGOHUD=1 gamemoderun '/a b/app' -f"]
        );
        let args = ["it's".to_string(), "--flag".into()];
        assert_eq!(command("", Path::new("/app"), &args).unwrap(), ["/app", "it's", "--flag"], "arguments after the program");
        assert_eq!(
            command("%command% -f", Path::new("/a b/app"), &args).unwrap(),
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
}
