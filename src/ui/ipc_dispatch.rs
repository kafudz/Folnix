//! Requests forwarded by later `folnix` processes.

use super::*;

pub(super) fn dispatch_ipc_request(state: &AppState, request: IpcRequest) {
    let mut arguments: Vec<OsString> = Vec::with_capacity(request.arguments.len());
    for argument in &request.arguments {
        arguments.push(OsString::from(argument));
    }
    let parsed = crate::cli::parse_args(arguments);
    let Ok(crate::cli::CliAction::Run(options)) = parsed else {
        return;
    };
    if options.desktop_off {
        state.close_desktop();
        return;
    }
    if options.desktop || options.one_screen {
        state.show_desktop();
    }
    if options.desktop_pref || options.show_pref.is_some() {
        state.show_preferences(None);
    }
    let wallpaper_action = options.set_wallpaper.is_some() || options.wallpaper_mode.is_some();
    if wallpaper_action {
        let mut config = state.config.borrow_mut();
        if let Some(wallpaper) = options.set_wallpaper {
            config.wallpaper = Some(wallpaper);
        }
        if let Some(mode) = options.wallpaper_mode {
            config.wallpaper_mode = parse_wallpaper_mode(&mode);
        }
        drop(config);
        state.save_config();
    }

    if options.stick || options.unstick {
        let last = state.last_window();
        let target = last.as_ref().map(|window| window.window.clone());
        if let Some(window) = target {
            if options.stick {
                window.stick();
            } else {
                window.unstick();
            }
        }
    }

    let mut paths = options.directories;
    for path in &mut paths {
        if path.is_relative() && !is_virtual_path(path) {
            *path = request.cwd.join(&*path);
        }
    }
    let wants_desktop = options.desktop || options.one_screen;
    let ordinary_launch = !wants_desktop
        && !options.desktop_pref
        && options.show_pref.is_none()
        && !options.stick
        && !options.unstick
        && !wallpaper_action;
    if !paths.is_empty() {
        state.open_paths(paths, true);
    } else if ordinary_launch {
        // A normal launch creates a fresh window in the caller's current
        // workspace instead of switching away to an older window. This is
        // particularly important on DWM, where there is no EWMH workspace
        // switching for the existing process to request.
        state.open_paths(vec![window_default_path(&state.config.borrow())], true);
    } else if let Some(window) = state.last_window() {
        window.window.present();
    }

    if options.find_files {
        if let Some(window) = state.last_window() {
            window.show_search();
        }
    }
}
