//! GTK 3 file-manager shell.
//!
//! The GUI intentionally uses the same model and file-operation modules as the
//! safe core.  Directory scans and recursive searches run on worker threads and
//! feed the GTK main loop through bounded, coalescing channels.  Large folders
//! are inserted into the view in small idle batches so opening a 100k-entry
//! directory does not freeze the toolkit.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    thread,
    time::{Instant, SystemTime},
};

use gtk::{
    gdk, gdk_pixbuf, gio, glib, pango,
    prelude::*,
    {
        Align, ApplicationWindow, Box as GtkBox, Button, CellRendererPixbuf, CellRendererText,
        DestDefaults, DialogFlags, Entry, EntryIconPosition, IconSize, IconView, Label, ListStore,
        Notebook, Orientation, Paned, PolicyType, ReliefStyle, ResponseType, ScrolledWindow,
        SearchEntry, SelectionMode, ShadowType, Stack, TreePath, TreeView, TreeViewColumn,
    },
};

use crate::{
    archive::{self, ArchiveFormat},
    bookmarks::{self, Bookmarks},
    cli::CliOptions,
    config::{AppConfig, Session, SidePaneMode, ViewMode},
    filter::HiddenFilter,
    ipc::{self, IpcRequest, IpcServer},
    model::{
        insertion_index, scan_directory, DirectoryScan, EntryKind, FileEntry, ScanCancellation,
        ScanError, SortField, SortOptions,
    },
    ops::{self, ExistingTarget},
    search::{self, SearchOptions},
    trash::TrashContext,
};

const ICON_COLUMN: i32 = 0;
const ICON_NAME_COLUMN: i32 = 1;
const ICON_PATH_COLUMN: i32 = 2;
const ICON_SIZE_COLUMN: i32 = 3;
const ICON_TYPE_COLUMN: i32 = 4;
const ICON_MODIFIED_COLUMN: i32 = 5;

const LIST_ICON_COLUMN: i32 = 0;
const LIST_NAME_COLUMN: i32 = 1;
const LIST_SIZE_COLUMN: i32 = 2;
const LIST_TYPE_COLUMN: i32 = 3;
const LIST_MODIFIED_COLUMN: i32 = 4;
const LIST_PATH_COLUMN: i32 = 5;

/// Icon sizes in pixels.  Icon view uses large icons, thumbnail view uses
/// even larger ones, and the compact list/sidebar keep small icons so rows
/// stay tight.
const ICON_VIEW_PX: i32 = 72;
// GtkIconView treats this as a layout hint: the pixbuf's minimum size keeps
// cells large enough for the icon while the smaller hint packs columns closer.
const ICON_VIEW_ITEM_WIDTH: i32 = 56;
const THUMB_VIEW_ICON_PX: i32 = 96;
const THUMB_VIEW_IMAGE_PX: i32 = 160;
const LIST_ICON_PX: i32 = 18;
const SIDEBAR_ICON_PX: i32 = 18;
const ICON_ZOOM_MIN: i32 = -4;
const ICON_ZOOM_MAX: i32 = 4;
const ICON_ZOOM_STEP: i32 = 16;

type ThumbnailCache = Rc<RefCell<HashMap<PathBuf, (Option<SystemTime>, i32, gdk_pixbuf::Pixbuf)>>>;

const APP_CSS: &str = include_str!("style.css");

/// Entry point used by `main.rs`.  Returns an error string only for failures
/// that happen before the GTK event loop can present its own dialog.
mod actions;
mod desktop;
mod icons;
mod ipc_dispatch;
mod launch;
mod main_window;
mod pane;
mod preferences;
mod queue;
mod sidebar;
mod state;
mod tabs;
mod window;

use self::{desktop::*, icons::*, launch::*, pane::*, preferences::*, sidebar::*};
use tabs::{is_virtual_path, APPLICATIONS_VIEW_PATH, COMPUTER_VIEW_PATH, TRASH_VIEW_PATH};

/// Test-binary surface (tests/gtk_tests.rs).
#[doc(hidden)]
pub use main_window::MainWindow;
pub use state::AppState;
pub use tabs::BrowserPage;

use ipc_dispatch::dispatch_ipc_request;

#[doc(hidden)]
pub fn trash_view_entries_for_tests() -> Vec<crate::model::FileEntry> {
    tabs::trash_view_entries()
}

pub fn run(options: CliOptions) -> Result<(), String> {
    let socket = ipc::socket_path();
    if !options.new_instance && ipc::instance_responsive(&socket) {
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        let arguments = env::args_os()
            .skip(1)
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        let request = IpcRequest {
            cwd,
            screen: 0,
            arguments,
        };
        return ipc::send_request(&socket, &request)
            .map_err(|error| format!("cannot contact running instance: {error}"));
    }
    if options.desktop_off {
        // Nothing is running, so there is no desktop manager to stop.
        return Ok(());
    }

    let app = gtk::Application::builder()
        .application_id("org.github.kafudz.Folnix")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_startup(|_| {
        install_css();
        install_window_icon();
    });

    let initialized = Rc::new(Cell::new(false));
    let state_holder: Rc<RefCell<Option<AppState>>> = Rc::new(RefCell::new(None));
    let options = Rc::new(RefCell::new(Some(options)));

    app.connect_activate({
        let initialized = Rc::clone(&initialized);
        let state_holder = Rc::clone(&state_holder);
        let options = Rc::clone(&options);
        move |app| {
            if !initialized.replace(true) {
                let options = options.borrow_mut().take().unwrap_or_default();
                let state = AppState::new(app.clone(), &options);
                *state_holder.borrow_mut() = Some(state.clone());
                if !state.install_ipc_server() {
                    // Another primary won the startup race. Do not create a
                    // competing GUI process whose IPC socket cannot be used
                    // for forwarding from other workspaces.
                    app.quit();
                    return;
                }
                state.open_startup(&options);
            } else if let Some(state) = state_holder.borrow().as_ref() {
                state.open_paths(vec![window_default_path(&state.config.borrow())], true);
            }
        }
    });

    let program = env::args().next().unwrap_or_else(|| "folnix".into());
    let _ = app.run_with_args(&[program.as_str()]);
    Ok(())
}

/// Built in, so the icon shows even when Folnix is run uninstalled.
fn install_window_icon() {
    let bytes = include_bytes!("../../data/icons/hicolor/128x128/apps/folnix.png");
    let loader = gdk_pixbuf::PixbufLoader::new();
    if loader.write(bytes).is_ok() && loader.close().is_ok() {
        if let Some(icon) = loader.pixbuf() {
            gtk::Window::set_default_icon(&icon);
        }
    }
}

fn install_css() {
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(APP_CSS.as_bytes());
    if let Some(screen) = gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

/// Forward events from a background thread into the GTK main loop.
///
/// Replaces the deprecated `glib::MainContext::channel` (scheduled for
/// removal in gtk-rs): the worker sends on a standard async-channel and
/// this helper drives the receiver with `spawn_future_local`. `on_event`
/// returns `false` to stop forwarding (one-shot results) or `true` to
/// keep going (progress streams, IPC requests).
pub(crate) fn spawn_forwarder<T: Send + 'static>(
    receiver: async_channel::Receiver<T>,
    mut on_event: impl FnMut(T) -> bool + 'static,
) {
    glib::spawn_future_local(async move {
        while let Ok(value) = receiver.recv().await {
            if !on_event(value) {
                break;
            }
        }
    });
}

fn add_column(view: &TreeView, title: &str, icon_column: i32, text_column: i32, expand: bool) {
    let column = TreeViewColumn::new();
    column.set_title(title);
    column.set_expand(expand);
    column.set_resizable(true);
    // Fixed widths let the list use fixed row heights, so it does not
    // measure every row of a big folder.
    column.set_sizing(gtk::TreeViewColumnSizing::Fixed);
    column.set_fixed_width(if expand { 220 } else { 120 });
    if icon_column >= 0 {
        let icon = CellRendererPixbuf::new();
        glib::object::ObjectExt::set_property(&icon, "xpad", 8u32);
        glib::object::ObjectExt::set_property(&icon, "ypad", 6u32);
        gtk::prelude::CellLayoutExt::pack_start(&column, &icon, false);
        gtk::prelude::CellLayoutExt::add_attribute(&column, &icon, "pixbuf", icon_column);
    }
    let text = CellRendererText::new();
    text.set_ellipsize(pango::EllipsizeMode::End);
    glib::object::ObjectExt::set_property(&text, "xpad", 8u32);
    glib::object::ObjectExt::set_property(&text, "ypad", 6u32);
    gtk::prelude::CellLayoutExt::pack_start(&column, &text, true);
    gtk::prelude::CellLayoutExt::add_attribute(&column, &text, "text", text_column);
    view.append_column(&column);
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::time::UNIX_EPOCH;

    use super::*;

    #[test]
    fn recognizes_webp_heif_and_tiff_images() {
        for name in [
            "a.webp", "a.WEBP", "a.heic", "a.heif", "a.avif", "a.tif", "a.tiff", "a.png",
        ] {
            assert!(
                crate::thumbs::is_image(Path::new(name)),
                "{name} should be an image"
            );
        }
        assert!(!crate::thumbs::is_image(Path::new("a.txt")));
        assert!(!crate::thumbs::is_image(Path::new("a.rar")));
    }

    #[test]
    fn editor_argv_expands_exec_field_codes() {
        let path = Path::new("/tmp/notes.txt");
        assert_eq!(
            editor_argv("nvim %F", path, "file:///tmp/notes.txt"),
            vec![OsString::from("nvim"), OsString::from("/tmp/notes.txt")]
        );
        assert_eq!(
            editor_argv("code --reuse-window %f", path, "file:///tmp/notes.txt"),
            vec![
                OsString::from("code"),
                OsString::from("--reuse-window"),
                OsString::from("/tmp/notes.txt"),
            ]
        );
        assert_eq!(
            editor_argv(
                "sh -c \"exec editor 'a b' %%\" %u",
                path,
                "file:///tmp/notes.txt"
            ),
            vec![
                OsString::from("sh"),
                OsString::from("-c"),
                OsString::from("exec editor 'a b' %"),
                OsString::from("file:///tmp/notes.txt"),
            ]
        );
    }

    #[test]
    fn terminal_command_parsing() {
        let dir = Path::new("/tmp/somewhere");
        let (program, args) = terminal_command_candidate("st-rust", dir).unwrap();
        assert_eq!(program, "st-rust");
        assert_eq!(
            args.first().map(|a| a.to_string_lossy().into_owned()),
            Some("-e".to_owned())
        );
        assert!(args.iter().any(|a| a.to_string_lossy() == "/tmp/somewhere"));

        let (program, args) = terminal_command_candidate("gnome-terminal", dir).unwrap();
        assert_eq!(program, "gnome-terminal");
        assert_eq!(
            args,
            vec![OsString::from("--working-directory=/tmp/somewhere")]
        );

        let (_, args) = terminal_command_candidate("foot --working-directory={dir}", dir).unwrap();
        assert_eq!(
            args,
            vec![OsString::from("--working-directory=/tmp/somewhere")]
        );

        assert!(terminal_command_candidate("", dir).is_none());
        assert!(terminal_command_candidate("   ", dir).is_none());
    }

    #[test]
    fn formats_sizes_with_correct_units() {
        assert_eq!(crate::format::format_size(999), "999 B");
        assert_eq!(crate::format::format_size(1536), "1.5 KiB");
        assert_eq!(crate::format::format_size(1024 * 1024), "1.0 MiB");
        assert_eq!(crate::format::format_size(395_821_907_968), "368.6 GiB");
        assert_eq!(crate::format::format_gb(395_821_907_968), "395.8 GB");
    }

    #[test]
    fn folder_size_sums_files_recursively() {
        let dir = temp_dir("folder-size");
        fs::write(dir.join("a.txt"), b"12345").unwrap();
        let sub = dir.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("b.bin"), b"123").unwrap();

        let total = crate::format::folder_size(&dir);
        assert_eq!(total.bytes, 8);
        assert_eq!(total.items, 3);

        // A symlink back to the folder itself must not be followed.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&dir, dir.join("loop")).unwrap();
            let total = crate::format::folder_size(&dir);
            assert_eq!(
                total.bytes,
                8 + fs::symlink_metadata(dir.join("loop")).unwrap().len()
            );
            assert_eq!(total.items, 4);
        }

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copy_path_text_renders_paths_and_uris() {
        let paths = vec![PathBuf::from("/tmp/a b.txt"), PathBuf::from("/tmp/c.txt")];
        assert_eq!(
            crate::format::copy_path_text(&paths, false),
            "/tmp/a b.txt\n/tmp/c.txt"
        );
        assert_eq!(
            crate::format::copy_path_text(&paths, true),
            "file:///tmp/a%20b.txt\nfile:///tmp/c.txt"
        );
        assert_eq!(crate::format::format_size_detailed(500), "500 B");
        assert_eq!(
            crate::format::format_size_detailed(1536),
            "1.5 KiB (1536 bytes)"
        );
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("folnix-ui-{tag}-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn plans_drop_and_marks_existing_targets() {
        let dir = temp_dir("drop-plan");
        let source_dir = dir.join("source");
        let destination = dir.join("destination");
        fs::create_dir(&source_dir).unwrap();
        fs::create_dir(&destination).unwrap();
        let source = source_dir.join("file.txt");
        fs::write(&source, b"new").unwrap();

        let transfers =
            crate::transfer::plan_drop(&destination, vec![source.clone()], false).unwrap();
        assert_eq!(transfers.len(), 1);
        assert_eq!(transfers[0].target, destination.join("file.txt"));
        assert!(!transfers[0].exists);
        assert!(!transfers[0].replace);

        fs::write(destination.join("file.txt"), b"old").unwrap();
        let transfers = crate::transfer::plan_drop(&destination, vec![source], false).unwrap();
        assert!(transfers[0].exists);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plan_drop_skips_same_folder_and_duplicate_sources() {
        let dir = temp_dir("drop-skip");
        let source = dir.join("file.txt");
        fs::write(&source, b"payload").unwrap();

        let transfers =
            crate::transfer::plan_drop(&dir, vec![source.clone(), source], true).unwrap();
        assert!(transfers.is_empty());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cross_device_detects_different_filesystems() {
        let dir = temp_dir("cross-device");
        let file = dir.join("a.txt");
        fs::write(&file, b"x").unwrap();
        assert!(!crate::transfer::cross_device(&file, &dir));
        // /dev is a different device than any regular temp directory.
        assert!(crate::transfer::cross_device(&file, Path::new("/dev")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plan_drop_rejects_moving_folder_into_itself() {
        let dir = temp_dir("drop-nested");
        let source = dir.join("source");
        let nested = source.join("nested");
        fs::create_dir_all(&nested).unwrap();

        let error = crate::transfer::plan_drop(&nested, vec![source], false).unwrap_err();
        assert!(error.contains("into itself"));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detects_executable_candidates() {
        let dir = temp_dir("exec-candidate");

        let script = dir.join("run.sh");
        fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
        assert!(crate::properties::is_executable_candidate(
            &script,
            &fs::metadata(&script).unwrap()
        ));

        let shebang = dir.join("tool");
        fs::write(&shebang, b"#!/usr/bin/env python3\n").unwrap();
        assert!(crate::properties::is_executable_candidate(
            &shebang,
            &fs::metadata(&shebang).unwrap()
        ));

        let appimage = dir.join("Tool.AppImage");
        fs::write(&appimage, b"not really an appimage").unwrap();
        assert!(crate::properties::is_executable_candidate(
            &appimage,
            &fs::metadata(&appimage).unwrap()
        ));

        let plain = dir.join("notes.txt");
        fs::write(&plain, b"just text").unwrap();
        assert!(!crate::properties::is_executable_candidate(
            &plain,
            &fs::metadata(&plain).unwrap()
        ));

        assert!(!crate::properties::is_executable_candidate(
            &dir,
            &fs::metadata(&dir).unwrap()
        ));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn set_executable_toggles_execute_bits() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("exec-mode");
        let script = dir.join("run.sh");
        fs::write(&script, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!crate::properties::is_executable(
            &fs::metadata(&script).unwrap()
        ));

        crate::properties::set_executable(&script, true).unwrap();
        let mode = fs::metadata(&script).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);

        crate::properties::set_executable(&script, false).unwrap();
        let mode = fs::metadata(&script).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detects_picture_heavy_folders() {
        let dir = std::env::temp_dir().join(format!("folnix-thumbs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(!folder_prefers_thumbnails(&dir));

        fs::write(dir.join("one.png"), b"x").unwrap();
        fs::write(dir.join("two.jpg"), b"x").unwrap();
        fs::write(dir.join("notes.txt"), b"x").unwrap();
        assert!(folder_prefers_thumbnails(&dir));

        fs::remove_dir_all(&dir).unwrap();
    }
}
