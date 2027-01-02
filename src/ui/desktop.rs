//! Desktop mode: the background window with ~/Desktop icons, wallpaper,
//! and its right-click menu (terminal, reload, wallpaper, preferences).

use super::*;
use crate::config::WallpaperMode;

/// (Re)populate the desktop icon store from ~/Desktop, sorted by name.
fn populate_desktop_icons(state: &AppState, store: &ListStore) {
    store.clear();
    let desktop_dir = home_dir().join("Desktop");
    if !desktop_dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(&desktop_dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort_by_key(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    for path in paths {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let icon = match fs::metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {
                load_theme_icon(&state.icon_theme, "folder", 48).unwrap_or_else(|| blank_pixbuf(48))
            }
            _ => load_theme_icon(&state.icon_theme, "text-x-generic", 48)
                .unwrap_or_else(|| blank_pixbuf(48)),
        };
        let uri = bookmarks::path_to_uri(&path);
        store.insert_with_values(None, &[(0, &icon), (1, &name), (2, &uri)]);
    }
}

/// "Set as Wallpaper" on a picture. The choice is saved, then shown by
/// Folnix's own desktop if it is running, otherwise by `feh`, which
/// plain window managers use (it writes ~/.fehbg for the next login).
pub(super) fn set_wallpaper(state: &AppState, parent: &ApplicationWindow, image: &Path) {
    if let Err(error) = gdk_pixbuf::Pixbuf::from_file(image) {
        crate::dialogs::show_error(
            Some(parent),
            &format!("Cannot use {} as wallpaper: {error}", image.display()),
        );
        return;
    }
    state.config.borrow_mut().wallpaper = Some(image.to_path_buf());
    state.save_config();
    if state.desktop_window.borrow().is_some() {
        state.close_desktop();
        state.show_desktop();
        return;
    }
    let option = match state.config.borrow().wallpaper_mode {
        WallpaperMode::Fit => "--bg-max",
        WallpaperMode::Stretch | WallpaperMode::Screen => "--bg-scale",
        WallpaperMode::Center => "--bg-center",
        WallpaperMode::Tile => "--bg-tile",
        WallpaperMode::Fill | WallpaperMode::Crop | WallpaperMode::Color => "--bg-fill",
    };
    let applied = std::process::Command::new("feh")
        .arg(option)
        .arg(image)
        .status();
    if !applied.is_ok_and(|status| status.success()) {
        crate::dialogs::show_error(
            Some(parent),
            "The wallpaper was saved but could not be applied. Install feh, \
             or start the Folnix desktop with: folnix --desktop",
        );
    }
}

/// The picture sized for a `width` x `height` screen.
fn scaled_wallpaper(
    picture: &gdk_pixbuf::Pixbuf,
    mode: WallpaperMode,
    width: i32,
    height: i32,
) -> Option<gdk_pixbuf::Pixbuf> {
    let (w, h) = (f64::from(picture.width()), f64::from(picture.height()));
    let (across, down) = (f64::from(width) / w, f64::from(height) / h);
    let scale = |factor: f64| {
        picture.scale_simple(
            ((w * factor).round() as i32).max(1),
            ((h * factor).round() as i32).max(1),
            gdk_pixbuf::InterpType::Bilinear,
        )
    };
    match mode {
        WallpaperMode::Stretch | WallpaperMode::Screen => {
            picture.scale_simple(width, height, gdk_pixbuf::InterpType::Bilinear)
        }
        WallpaperMode::Fit => scale(across.min(down)),
        WallpaperMode::Center | WallpaperMode::Tile => Some(picture.clone()),
        // Cover the screen and cut off what sticks out.
        WallpaperMode::Fill | WallpaperMode::Crop | WallpaperMode::Color => {
            let cover = scale(across.max(down))?;
            let (cw, ch) = (cover.width().min(width), cover.height().min(height));
            Some(cover.new_subpixbuf((cover.width() - cw) / 2, (cover.height() - ch) / 2, cw, ch))
        }
    }
}

pub(super) fn create_desktop_window(state: AppState) -> ApplicationWindow {
    let window = ApplicationWindow::builder()
        .application(&state.app)
        .title("Folnix Desktop")
        .decorated(false)
        .skip_taskbar_hint(true)
        .skip_pager_hint(true)
        .build();
    window.set_type_hint(gdk::WindowTypeHint::Desktop);
    window.set_keep_below(true);
    window.set_accept_focus(false);
    let desktop_dir = home_dir().join("Desktop");
    let store = ListStore::new(&[
        gdk_pixbuf::Pixbuf::static_type(),
        glib::Type::STRING,
        glib::Type::STRING,
    ]);
    let view = IconView::with_model(&store);
    view.set_text_column(1);
    view.set_pixbuf_column(0);
    view.set_selection_mode(SelectionMode::Single);
    view.set_item_width(112);
    view.set_spacing(10);
    gtk::prelude::WidgetExt::set_margin(&view, 20);
    view.set_activate_on_single_click(false);

    populate_desktop_icons(&state, &store);

    let this_store = store.clone();
    let this_window = window.clone();
    view.connect_item_activated(move |_, tree_path| {
        if let Some(iter) = this_store.iter(tree_path) {
            if let Ok(uri) = this_store.value(&iter, 2).get::<String>() {
                if let Some(path) = bookmarks::uri_to_path(&uri) {
                    if path.is_dir() {
                        let _ = gtk::show_uri_on_window(
                            Some(&this_window),
                            &bookmarks::path_to_uri(&path),
                            0,
                        );
                    } else {
                        launch_path(Some(&this_window), &path);
                    }
                }
            }
        }
    });

    let background = gtk::EventBox::new();
    background.add(&view);

    // Right-click on the desktop itself: terminal here, refresh,
    // wallpaper picker, and desktop preferences.
    {
        let menu_state = state.clone();
        let menu_store = store.clone();
        let menu_window = window.clone();
        let menu_dir = desktop_dir.clone();
        background.connect_button_press_event(move |_, event| {
            if event.button() != 3 {
                return glib::Propagation::Proceed;
            }
            let menu = gtk::Menu::new();

            let terminal = menu_item("Open in Terminal", "");
            let term_state = menu_state.clone();
            let term_dir = menu_dir.clone();
            terminal.connect_activate(move |_| {
                let configured = term_state.config.borrow().terminal_command.clone();
                if let Some((program, mut args, base)) = terminal_prefix(&term_dir, &configured) {
                    // Mirror launch_in_default_terminal's per-terminal
                    // command separators, with an explicit shell for
                    // terminals that need a command to run.
                    match base.as_str() {
                        "st" | "st-rust" | "kitty" | "foot" | "wezterm" => {}
                        "gnome-terminal" | "mate-terminal" => {
                            args.push("--".into());
                            args.push("sh".into());
                        }
                        "terminator" => {
                            args.push("-x".into());
                            args.push("sh".into());
                        }
                        _ => {
                            args.push("-e".into());
                            args.push("sh".into());
                        }
                    }
                    let mut command = std::process::Command::new(&program);
                    command.args(&args).current_dir(&term_dir);
                    let _ = spawn_reaping(&mut command);
                }
            });
            menu.append(&terminal);

            let refresh = menu_item("Reload", "");
            let refresh_state = menu_state.clone();
            let refresh_store = menu_store.clone();
            refresh
                .connect_activate(move |_| populate_desktop_icons(&refresh_state, &refresh_store));
            menu.append(&refresh);

            let wallpaper = menu_item("Change Wallpaper…", "");
            let wall_state = menu_state.clone();
            let wall_window = menu_window.clone();
            wallpaper.connect_activate(move |_| {
                let dialog = gtk::FileChooserDialog::new(
                    Some("Select Wallpaper"),
                    Some(&wall_window),
                    gtk::FileChooserAction::Open,
                );
                dialog.add_button("Cancel", gtk::ResponseType::Cancel);
                dialog.add_button("Select", gtk::ResponseType::Accept);
                let filter = gtk::FileFilter::new();
                filter.add_mime_type("image/*");
                dialog.add_filter(filter);
                if dialog.run() == gtk::ResponseType::Accept {
                    if let Some(file) = dialog.filename() {
                        wall_state.config.borrow_mut().wallpaper = Some(file);
                        wall_state.save_config();
                        wall_state.close_desktop();
                        wall_state.show_desktop();
                    }
                }
                dialog.close();
            });
            menu.append(&wallpaper);

            menu.append(&gtk::SeparatorMenuItem::new());
            let prefs = menu_item("Preferences", "");
            let pref_state = menu_state.clone();
            let pref_window = menu_window.clone();
            prefs.connect_activate(move |_| pref_state.show_preferences(Some(&pref_window)));
            menu.append(&prefs);

            menu.show_all();
            menu.popup_easy(event.button(), event.time());
            glib::Propagation::Stop
        });
    }
    let config = state.config.borrow();
    if let Some(wallpaper) = &config.wallpaper {
        if let Ok(pixbuf) = gdk_pixbuf::Pixbuf::from_file(wallpaper) {
            // Size the picture to the screen: unscaled, a large photo
            // would force the desktop window to its own size.
            let screen = gdk::Display::default()
                .and_then(|display| display.primary_monitor().or_else(|| display.monitor(0)))
                .map(|monitor| monitor.geometry());
            let pixbuf = screen
                .and_then(|area| {
                    scaled_wallpaper(&pixbuf, config.wallpaper_mode, area.width(), area.height())
                })
                .unwrap_or(pixbuf);
            let image = gtk::Image::from_pixbuf(Some(&pixbuf));
            image.set_halign(Align::Fill);
            image.set_valign(Align::Fill);
            // The icon layer paints a solid background by default,
            // which would cover the picture.
            window.style_context().add_class("folnix-wallpaper");
            let overlay = gtk::Overlay::new();
            overlay.add(&image);
            overlay.add_overlay(&background);
            window.add(&overlay);
            window.show_all();
            return window;
        }
    }
    window.add(&background);
    window.show_all();
    window
}
