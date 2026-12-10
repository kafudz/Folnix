//! Command-line compatibility model based on the target PCManFM manual page.

use std::{ffi::OsString, path::PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliOptions {
    pub daemon_mode: bool,
    pub profile: Option<OsString>,
    pub no_desktop: bool,
    pub desktop: bool,
    pub desktop_off: bool,
    pub desktop_pref: bool,
    pub one_screen: bool,
    pub new_window: bool,
    pub role: Option<OsString>,
    pub wallpaper_mode: Option<String>,
    pub set_wallpaper: Option<PathBuf>,
    pub show_pref: Option<OsString>,
    pub find_files: bool,
    pub stick: bool,
    pub unstick: bool,
    pub new_instance: bool,
    pub directories: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Version,
    Run(CliOptions),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError(pub String);

pub fn parse_args<I>(args: I) -> Result<CliAction, CliError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut iter = args.into_iter();
    let mut options = CliOptions::default();

    while let Some(argument) = iter.next() {
        let Some(arg) = argument.to_str() else {
            options.directories.push(PathBuf::from(argument));
            continue;
        };

        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg, None),
        };

        match name {
            "-h" | "--help" => return Ok(CliAction::Help),
            "--version" => return Ok(CliAction::Version),
            "-d" | "--daemon-mode" => options.daemon_mode = true,
            "-p" | "--profile" => {
                options.profile = Some(next_value(&mut iter, name, inline_value)?)
            }
            "--no-desktop" => options.no_desktop = true,
            "--desktop" => options.desktop = true,
            "--desktop-off" => options.desktop_off = true,
            "--desktop-pref" => options.desktop_pref = true,
            "--one-screen" => options.one_screen = true,
            "-n" | "--new-win" | "--new-window" => options.new_window = true,
            "--role" => options.role = Some(next_value(&mut iter, name, inline_value)?),
            "-w" | "--set-wallpaper" => {
                options.set_wallpaper =
                    Some(PathBuf::from(next_value(&mut iter, name, inline_value)?));
            }
            "--wallpaper-mode" => {
                let value = next_value(&mut iter, name, inline_value)?;
                let value = value
                    .into_string()
                    .map_err(|_| CliError("wallpaper mode must be UTF-8".into()))?;
                if !matches!(
                    value.as_str(),
                    "color" | "stretch" | "fit" | "center" | "tile" | "crop" | "screen"
                ) {
                    return Err(CliError(format!("invalid wallpaper mode: {value}")));
                }
                options.wallpaper_mode = Some(value);
            }
            "--show-pref" => options.show_pref = Some(next_value(&mut iter, name, inline_value)?),
            "-f" | "--find-files" => options.find_files = true,
            "--stick" => options.stick = true,
            "--unstick" => options.unstick = true,
            "--new-instance" => options.new_instance = true,
            _ if name.starts_with('-') => return Err(CliError(format!("unknown option: {name}"))),
            _ => options.directories.push(PathBuf::from(arg)),
        }
    }

    if options.desktop && options.desktop_off {
        return Err(CliError(
            "--desktop and --desktop-off cannot be used together".into(),
        ));
    }
    Ok(CliAction::Run(options))
}

fn next_value<I>(iter: &mut I, option: &str, inline: Option<String>) -> Result<OsString, CliError>
where
    I: Iterator<Item = OsString>,
{
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(CliError(format!("{option} requires a value")));
        }
        return Ok(OsString::from(value));
    }
    iter.next()
        .ok_or_else(|| CliError(format!("{option} requires a value")))
}

pub const HELP: &str = r#"pcmanfm-rust - Rust PCManFM implementation

Usage: pcmanfm-rust [OPTIONS] [DIRECTORY...]

Global options:
  -d, --daemon-mode          Run as a daemon
  -p, --profile PROFILE      Select a configuration profile
      --no-desktop           Do not manage the desktop

Instance options:
      --desktop              Launch desktop management
      --desktop-off          Stop desktop management
      --desktop-pref         Open desktop preferences
      --one-screen           Manage only the current X screen
  -n, --new-win              Open directories in a new window
      --role ROLE            Set the X window role
  -w, --set-wallpaper FILE   Set desktop wallpaper
      --wallpaper-mode MODE  color|stretch|fit|center|tile|crop|screen
      --show-pref PAGE       Open preferences at PAGE
  -f, --find-files           Open file search
      --stick                Keep the window on all workspaces
      --unstick              Release the window from all workspaces
      --new-instance         Start a separate process instead of forwarding

  -h, --help                 Show this help
      --version              Show version

The GTK 3 interface supports local file management, tabs, search, Trash,
bookmarks, preferences, and single-instance dispatch.
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn os(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_upstream_style_aliases_and_paths() {
        let parsed = parse_args(os(&[
            "-d",
            "-p",
            "work",
            "--new-win",
            "--wallpaper-mode=crop",
            "--set-wallpaper",
            "/tmp/wall paper.jpg",
            "/home/user",
        ]))
        .unwrap();
        let CliAction::Run(options) = parsed else {
            panic!("expected run options")
        };
        assert!(options.daemon_mode);
        assert!(options.new_window);
        assert_eq!(options.profile, Some(OsString::from("work")));
        assert_eq!(options.wallpaper_mode.as_deref(), Some("crop"));
        assert_eq!(
            options.set_wallpaper,
            Some(PathBuf::from("/tmp/wall paper.jpg"))
        );
        assert_eq!(options.directories, vec![PathBuf::from("/home/user")]);
    }

    #[test]
    fn rejects_missing_values_and_conflicting_desktop_modes() {
        assert!(parse_args(os(&["--profile"])).is_err());
        assert!(parse_args(os(&["--desktop", "--desktop-off"])).is_err());
    }
}
