//! Command-line surface, modelled on the upstream PCManFM manual page.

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
    /// Answer `org.freedesktop.FileManager1` on the session bus.
    FileManagerService,
    /// Make Folnix the default file manager for this user.
    SetDefault,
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
            "--file-manager-service" => return Ok(CliAction::FileManagerService),
            "--set-default" => return Ok(CliAction::SetDefault),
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
            _ => options.directories.push(local_path(arg)),
        }
    }

    if options.desktop && options.desktop_off {
        return Err(CliError(
            "--desktop and --desktop-off cannot be used together".into(),
        ));
    }
    Ok(CliAction::Run(options))
}

/// Desktop launchers may pass `file://` URIs (`Exec=folnix %U`).
fn local_path(argument: &str) -> PathBuf {
    if argument.starts_with("file:") {
        if let Ok((path, _)) = gtk::glib::filename_from_uri(argument) {
            return path;
        }
    }
    PathBuf::from(argument)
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

pub const HELP: &str = r#"Folnix - memory-safe file manager

Usage: folnix [OPTIONS] [DIRECTORY...]

Global options:
  -d, --daemon-mode          Run as a daemon
  -p, --profile PROFILE      Select a configuration profile
      --no-desktop           Do not manage the desktop
      --set-default          Make Folnix the default file manager
      --file-manager-service Serve "Show in folder" requests (D-Bus)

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

#[cfg(test)]
mod uri_tests {
    use super::*;

    #[test]
    fn file_uris_become_paths() {
        assert_eq!(
            local_path("file:///tmp/My%20Downloads"),
            PathBuf::from("/tmp/My Downloads")
        );
        assert_eq!(local_path("trash://"), PathBuf::from("trash://"));
        assert_eq!(local_path("notes"), PathBuf::from("notes"));
    }
}
