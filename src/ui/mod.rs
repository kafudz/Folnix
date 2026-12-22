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
    config::{AppConfig, SidePaneMode, ViewMode},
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

const APP_CSS: &str = r#"
* {
    border-radius: 2px;
}
window.csd {
    border-radius: 2px;
}
window.csd decoration {
    border-radius: 2px;
}
#folnix-titlebar {
    min-height: 0;
    padding: 0;
    margin: 0;
    border: none;
    background: none;
    box-shadow: none;
}
#folnix-toolbar {
    /* Same vertical padding as the search/address bars' margins,
       so this row is exactly as tall as the right pane's top row. */
    padding: 0 0 6px 0;
    background-color: transparent;
}
#folnix-toolbar button {
    /* Same height as the search/address bars (raised together
       with them by the measured-row-height override in window.rs). */
    min-height: 30px;
    min-width: 30px;
    padding: 0 2px;
    margin: 0 6px 0 0;
    border: none;
    border-radius: 2px;
    background-image: none;
    background-color: transparent;
    box-shadow: none;
    color: alpha(@theme_fg_color, 0.82);
}
#folnix-toolbar button:hover {
    background-color: alpha(@theme_fg_color, 0.07);
    color: @theme_fg_color;
}
#folnix-toolbar button:checked,
#folnix-toolbar button:active {
    background-color: alpha(@theme_fg_color, 0.09);
    color: @theme_fg_color;
}
#folnix-toolbar button:disabled {
    color: alpha(@theme_fg_color, 0.35);
    background-color: transparent;
}
#folnix-navrow {
    padding: 0 0 0 6px;
}
#folnix-navrow #folnix-topbar-button {
    margin: 0 6px 6px 0;
}
#folnix-topbar-button {
    min-height: 30px;
    min-width: 30px;
    padding: 0 2px;
    margin: 10px 6px 6px 6px;
    border: none;
    border-radius: 2px;
    background-image: none;
    background-color: transparent;
    box-shadow: none;
    color: alpha(@theme_fg_color, 0.82);
}
#folnix-topbar-button:hover {
    background-color: alpha(@theme_fg_color, 0.07);
    color: @theme_fg_color;
}
#folnix-main {
    border-radius: 2px;
    background-color: @theme_base_color;
}
#folnix-location {
    /* Same size and gaps as the sidebar search pill (2px corners) (window.rs
       raises both min-heights together to the measured row height). */
    min-height: 30px;
    margin: 10px 0 6px 6px;
    padding: 0 14px;
    border-radius: 2px;
    border: 1px solid alpha(@theme_fg_color, 0.14);
    background-image: none;
    background-color: alpha(@theme_fg_color, 0.04);
    box-shadow: none;
    -GtkEntry-primary-icon-spacing: 10;
}
#folnix-location:focus {
    border-color: alpha(@theme_selected_bg_color, 0.7);
    background-color: @theme_base_color;
}
#folnix-search {
    /* Default height; window.rs raises this via a CSS override to
       match the measured sidebar row height on the current theme.
       Side insets match the places/tree views. */
    min-height: 30px;
    margin: 10px 12px 6px 12px;
    padding: 0 14px;
    border-radius: 2px;
    border: 1px solid alpha(@theme_fg_color, 0.14);
    background-image: none;
    background-color: alpha(@theme_fg_color, 0.04);
    box-shadow: none;
    -GtkEntry-primary-icon-spacing: 10;
}
#folnix-search:focus {
    border-color: alpha(@theme_selected_bg_color, 0.7);
    background-color: @theme_base_color;
}
#folnix-sidebar {
    background-color: shade(@theme_bg_color, 1.02);
    border-radius: 2px;
}
paned {
    -GtkPaned-handle-size: 2;
}
#folnix-notebook scrolledwindow,
#folnix-notebook2 scrolledwindow {
    border-left: none;
    border-right: none;
}
paned > separator {
    min-width: 2px;
    background-color: alpha(@theme_fg_color, 0.1);
    background-image: none;
    border: none;
    box-shadow: none;
}
#folnix-statusbar {
    background-color: shade(@theme_bg_color, 1.02);
    border-top: 1px solid alpha(@theme_fg_color, 0.08);
    border-radius: 2px;
    padding: 2px 6px;
}
#folnix-disk-slider {
    min-width: 90px;
    min-height: 6px;
}
#folnix-disk-slider trough {
    min-height: 6px;
    border-radius: 2px;
}
#folnix-transfer {
    background-color: @theme_bg_color;
    border: 1px solid alpha(@theme_fg_color, 0.22);
    border-radius: 2px;
    box-shadow: 0 6px 20px alpha(black, 0.35);
    padding: 10px 14px;
}
#folnix-sidebar treeview {
    padding: 2px 0;
    border: none;
    box-shadow: none;
    background-color: transparent;
    font-weight: 500;
    color: alpha(@theme_fg_color, 0.82);
}
#folnix-sidebar scrollbar {
    opacity: 0;
    min-width: 0;
}
#folnix-status {
    min-height: 28px;
    padding: 1px 10px;
    font-weight: 500;
    color: alpha(@theme_fg_color, 0.75);
}
.icon-view {
    padding: 8px;
}
#folnix-sidebar treeview.view:selected,
#folnix-sidebar treeview.view:selected:focus,
#folnix-sidebar treeview:selected,
#folnix-sidebar treeview:selected:focus {
    background-color: alpha(@theme_fg_color, 0.09);
    color: @theme_fg_color;
    border: none;
    border-radius: 2px;
}
#folnix-notebook,
#folnix-notebook2 {
    background-color: @theme_base_color;
}
#folnix-notebook > header,
#folnix-notebook2 > header {
    background-color: @theme_base_color;
    background-image: none;
    border: none;
    box-shadow: none;
    padding: 4px 10px 4px 10px;
}
#folnix-notebook > header > tabs > tab,
#folnix-notebook2 > header > tabs > tab {
    min-height: 34px;
    margin: 3px 2px;
    padding: 0 8px;
    border: none;
    border-radius: 2px;
    background-image: none;
    background-color: transparent;
    box-shadow: none;
    font-weight: 500;
    color: alpha(@theme_fg_color, 0.75);
}
#folnix-notebook > header > tabs > tab:hover,
#folnix-notebook2 > header > tabs > tab:hover {
    background-color: alpha(@theme_fg_color, 0.05);
}
#folnix-notebook > header > tabs > tab:checked,
#folnix-notebook2 > header > tabs > tab:checked {
    background-color: alpha(@theme_fg_color, 0.09);
    color: @theme_fg_color;
    box-shadow: none;
}
#folnix-notebook > header > tabs > tab button,
#folnix-notebook2 > header > tabs > tab button {
    min-height: 16px;
    min-width: 16px;
    padding: 0;
    border-radius: 2px;
    background-image: none;
    background-color: transparent;
    box-shadow: none;
}
#folnix-notebook > header > tabs > tab button:hover,
#folnix-notebook2 > header > tabs > tab button:hover {
    background-color: alpha(@theme_fg_color, 0.12);
}
#folnix-notebook treeview.view,
#folnix-notebook2 treeview.view {
    background-color: transparent;
    border: none;
    box-shadow: none;
    color: alpha(@theme_fg_color, 0.88);
}
#folnix-notebook treeview.view header button,
#folnix-notebook2 treeview.view header button {
    min-height: 34px;
    padding: 0 10px;
    border: none;
    border-bottom: 1px solid alpha(@theme_fg_color, 0.08);
    border-radius: 2px;
    background-image: none;
    background-color: transparent;
    box-shadow: none;
    font-weight: 600;
    color: alpha(@theme_fg_color, 0.6);
}
#folnix-notebook treeview.view:selected,
#folnix-notebook treeview.view:selected:focus,
#folnix-notebook2 treeview.view:selected,
#folnix-notebook2 treeview.view:selected:focus {
    background-color: alpha(@theme_fg_color, 0.09);
    color: @theme_fg_color;
    border-radius: 2px;
}
#folnix-notebook iconview,
#folnix-notebook2 iconview {
    background-color: transparent;
}
#folnix-notebook iconview:selected,
#folnix-notebook iconview.cell:selected,
#folnix-notebook2 iconview:selected,
#folnix-notebook2 iconview.cell:selected {
    background-color: alpha(@theme_fg_color, 0.09);
    color: @theme_fg_color;
    border-radius: 2px;
}
menu,
.popup,
.csd.popup,
.csd.popup decoration {
    border-radius: 2px;
}
popover,
popover.background,
tooltip,
tooltip.background,
combobox window.popup,
combobox menu,
combobox menu menuitem,
menu menuitem:hover,
menu menuitem:selected,
modelbutton,
modelbutton:hover,
.menu menuitem,
.menu menuitem:hover,
.context-menu,
.context-menu menuitem,
dialog.csd,
dialog.csd decoration,
messagedialog.csd,
messagedialog.csd decoration {
    border-radius: 2px;
}
menu {
    padding: 4px;
}
menuitem {
    padding: 4px 8px;
    border-radius: 2px;
}
"#;

/// Entry point used by `main.rs`.  Returns an error string only for failures
/// that happen before the GTK event loop can present its own dialog.
mod actions;
mod desktop;
mod icons;
mod launch;
mod pane;
mod preferences;
mod sidebar;
mod tabs;
mod window;

use self::{desktop::*, icons::*, launch::*, pane::*, preferences::*, sidebar::*};
use tabs::TRASH_VIEW_PATH;

/// Test-binary surface (tests/gtk_tests.rs).
#[doc(hidden)]
pub use tabs::BrowserPage;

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
    app.connect_startup(|_| install_css());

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

#[derive(Clone, Default)]
struct ClipboardState {
    paths: Vec<PathBuf>,
    cut: bool,
}

#[derive(Clone)]
#[allow(missing_debug_implementations)]
pub struct AppState {
    app: gtk::Application,
    config: Rc<RefCell<AppConfig>>,
    bookmarks: Rc<RefCell<Bookmarks>>,
    icon_theme: gtk::IconTheme,
    clipboard: Rc<RefCell<ClipboardState>>,
    /// True while a drag started by this process is in flight, so drops between
    /// our own views move files and external drops copy them.
    internal_drag: Rc<Cell<bool>>,
    windows: Rc<RefCell<Vec<MainWindow>>>,
    profile: Option<OsString>,
    ipc_server: Rc<RefCell<Option<IpcServer>>>,
    desktop_window: Rc<RefCell<Option<ApplicationWindow>>>,
    thumbnail_cache: ThumbnailCache,
    ipc_primary: bool,
}

impl AppState {
    fn new(app: gtk::Application, options: &CliOptions) -> Self {
        let config = AppConfig::load_profile(options.profile.as_deref()).unwrap_or_else(|_| {
            let mut config = AppConfig::default();
            config.config_dir = crate::config::profile_config_path("default")
                .parent()
                .unwrap_or(Path::new("."))
                .to_path_buf();
            config
        });
        let bookmarks = Bookmarks::load().unwrap_or_default();
        let icon_theme = gtk::IconTheme::default().unwrap_or_default();
        Self {
            app,
            config: Rc::new(RefCell::new(config)),
            bookmarks: Rc::new(RefCell::new(bookmarks)),
            icon_theme,
            clipboard: Rc::new(RefCell::new(ClipboardState::default())),
            internal_drag: Rc::new(Cell::new(false)),
            windows: Rc::new(RefCell::new(Vec::new())),
            profile: options.profile.clone(),
            ipc_server: Rc::new(RefCell::new(None)),
            desktop_window: Rc::new(RefCell::new(None)),
            thumbnail_cache: Rc::new(RefCell::new(HashMap::new())),
            ipc_primary: !options.new_instance,
        }
    }

    /// Test-support constructor: explicit config dir, no profile
    /// loading and no env mutation (the old in-library test driver
    /// set XDG_* env vars, which is exactly what moving the driver
    /// into the test binary avoids).
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn for_tests(app: gtk::Application, config_dir: PathBuf) -> Self {
        let mut config = AppConfig::default();
        config.config_dir = config_dir;
        Self {
            app,
            config: Rc::new(RefCell::new(config)),
            bookmarks: Rc::new(RefCell::new(Bookmarks::default())),
            icon_theme: gtk::IconTheme::default().unwrap_or_default(),
            clipboard: Rc::new(RefCell::new(ClipboardState::default())),
            internal_drag: Rc::new(Cell::new(false)),
            windows: Rc::new(RefCell::new(Vec::new())),
            profile: None,
            ipc_server: Rc::new(RefCell::new(None)),
            desktop_window: Rc::new(RefCell::new(None)),
            thumbnail_cache: Rc::new(RefCell::new(HashMap::new())),
            ipc_primary: false,
        }
    }

    fn install_ipc_server(&self) -> bool {
        if self.ipc_server.borrow().is_some() {
            return true;
        }
        let (sender, receiver) = async_channel::unbounded();
        let state = self.clone();
        spawn_forwarder(receiver, move |request: IpcRequest| {
            dispatch_ipc_request(&state, request);
            true
        });
        match IpcServer::bind(
            ipc::socket_path_for(std::process::id(), self.ipc_primary),
            move |request| {
                let _ = sender.send_blocking(request);
            },
        ) {
            Ok(server) => {
                *self.ipc_server.borrow_mut() = Some(server);
                true
            }
            Err(error) => {
                eprintln!("folnix: cannot start single-instance socket: {error}");
                // A secondary process has its own PID socket, so an IPC
                // failure there should not prevent its window from opening.
                !self.ipc_primary
            }
        }
    }

    fn open_startup(&self, options: &CliOptions) {
        let wallpaper_action = options.set_wallpaper.is_some() || options.wallpaper_mode.is_some();
        if let Some(wallpaper) = &options.set_wallpaper {
            self.config.borrow_mut().wallpaper = Some(wallpaper.clone());
        }
        if let Some(mode) = &options.wallpaper_mode {
            self.config.borrow_mut().wallpaper_mode = parse_wallpaper_mode(mode);
        }
        if wallpaper_action {
            self.save_config();
            if !options.desktop && !options.one_screen && options.directories.is_empty() {
                crate::dialogs::show_error(None, "Desktop manager is not active.");
                self.app.quit();
                return;
            }
        }

        if options.desktop_off {
            self.close_desktop();
            return;
        }
        if options.desktop || options.one_screen {
            self.show_desktop();
        }
        if options.desktop_pref {
            self.show_preferences(None);
        }
        if options.show_pref.is_some() {
            self.show_preferences(None);
        }

        let preference_only = (options.desktop_pref || options.show_pref.is_some())
            && !options.desktop
            && !options.one_screen
            && options.directories.is_empty();

        if !options.directories.is_empty() {
            self.open_paths(options.directories.clone(), options.new_window);
        } else if (!options.desktop || options.new_window) && !preference_only {
            self.open_paths(
                vec![window_default_path(&self.config.borrow())],
                options.new_window,
            );
        }

        if options.find_files {
            if let Some(window) = self.last_window() {
                window.show_search();
            }
        }
        if preference_only {
            self.app.quit();
        }
    }

    fn last_window(&self) -> Option<MainWindow> {
        self.windows.borrow().last().cloned()
    }

    fn open_paths(&self, paths: Vec<PathBuf>, new_window: bool) {
        let mut directories: Vec<PathBuf> = Vec::new();
        for path in paths {
            let path = resolve_path(&path);
            match fs::metadata(&path) {
                Ok(metadata) if metadata.is_dir() => directories.push(path),
                Ok(_) => launch_path(None, &path),
                Err(error) => crate::dialogs::show_error(
                    None,
                    &format!("Cannot open {}: {error}", path.display()),
                ),
            }
        }
        if directories.is_empty() {
            if new_window || self.windows.borrow().is_empty() {
                directories.push(window_default_path(&self.config.borrow()));
            } else {
                return;
            }
        }

        if new_window || self.windows.borrow().is_empty() {
            let window = MainWindow::new(self.clone());
            self.windows.borrow_mut().push(window.clone());
            let mut first = true;
            for directory in directories {
                if first {
                    window.open_path(&directory, false);
                    first = false;
                } else {
                    window.open_path(&directory, true);
                }
            }
        } else if let Some(window) = self.last_window() {
            let mut first = false;
            for directory in directories {
                window.open_path(&directory, first);
                first = true;
            }
            window.window.present();
        }
    }

    fn save_config(&self) {
        let config = self.config.borrow();
        if let Err(error) = config.save_profile(self.profile.as_deref()) {
            eprintln!("folnix: cannot save configuration: {error}");
        }
    }

    fn save_window_state(&self, window: &ApplicationWindow) {
        let mut config = self.config.borrow_mut();
        let maximized = window.is_maximized();
        config.window_maximized = maximized;
        if !maximized {
            let (width, height) = window.size();
            config.window_width = width.max(320);
            config.window_height = height.max(240);
            let (x, y) = window.position();
            config.window_x = x;
            config.window_y = y;
            config.window_position_saved = true;
        }
    }

    fn show_preferences(&self, parent: Option<&ApplicationWindow>) {
        show_preferences_dialog(self, parent);
    }

    fn show_desktop(&self) {
        if self.desktop_window.borrow().is_some() {
            if let Some(window) = self.desktop_window.borrow().as_ref() {
                window.present();
            }
            return;
        }
        let window = create_desktop_window(self.clone());
        *self.desktop_window.borrow_mut() = Some(window.clone());
        window.show_all();
    }

    fn close_desktop(&self) {
        if let Some(window) = self.desktop_window.borrow_mut().take() {
            window.close();
        }
    }
}

#[derive(Clone)]
#[allow(missing_debug_implementations)]
pub struct MainWindow {
    state: AppState,
    window: ApplicationWindow,
    /// Both panes: index 0 is the main pane, index 1 the split pane.
    panes: [Pane; 2],
    split_pane: gtk::Paned,
    /// Whether the dual-pane view is logically open. Cannot rely on
    /// `notebook2.is_visible()` because `show_all()` un-hides descendants.
    dual: Rc<Cell<bool>>,
    /// Divider position as a fraction of the split pane width so the two
    /// panes keep their proportions when the window is resized.
    split_ratio: Rc<Cell<f64>>,
    split_dragging: Rc<Cell<bool>>,
    close_pane: Button,
    active_second: Rc<Cell<bool>>,
    status: Label,
    back: Button,
    forward: Button,
    up: Button,
    location: Entry,
    menu_button: Button,
    search_entry: SearchEntry,
    disk_status: Label,
    disk_bar: gtk::LevelBar,
    sidebar: TreeView,
    sidebar_box: GtkBox,
    side_pane_toggle: Button,
    sidebar_store: ListStore,
    tree_view: TreeView,
    tree_store: gtk::TreeStore,
    tree_loaded: Rc<RefCell<std::collections::HashSet<PathBuf>>>,
    pane: Paned,
    status_bar: GtkBox,
    volume_monitor: gio::VolumeMonitor,
    transfer_bar: gtk::ProgressBar,
    transfer_card: GtkBox,
    transfer_cancel_button: Button,
    transfer_title: Label,
    transfer_detail: Label,
}

impl MainWindow {
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn for_tests(state: AppState) -> Self {
        Self::new(state)
    }

    fn connect_volume_monitor(&self) {
        // Keep this exact monitor instance alive in the window struct:
        // dropping the only reference finalizes it and silently
        // disconnects these handlers, leaving the sidebar stale when
        // devices are plugged/unplugged.
        let monitor = &self.volume_monitor;
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Mount| this.rebuild_sidebar()
        };
        monitor.connect_mount_added(r);
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Mount| this.rebuild_sidebar()
        };
        monitor.connect_mount_removed(r);
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Mount| this.rebuild_sidebar()
        };
        monitor.connect_mount_changed(r);
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Volume| this.rebuild_sidebar()
        };
        monitor.connect_volume_added(r);
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Volume| this.rebuild_sidebar()
        };
        monitor.connect_volume_removed(r);
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Volume| this.rebuild_sidebar()
        };
        monitor.connect_volume_changed(r);
    }

    /// The pane for `second == false` (main) or `true` (split).
    fn pane(&self, second: bool) -> &Pane {
        &self.panes[usize::from(second)]
    }

    /// Which pane (0 or 1) currently holds the page rooted at `root`.
    fn pane_index_of(&self, root: &GtkBox) -> Option<usize> {
        self.panes
            .iter()
            .position(|pane| pane.index_of(root).is_some())
    }

    /// Every page in every pane, in pane order.
    pub fn all_pages(&self) -> Vec<BrowserPage> {
        self.panes.iter().flat_map(Pane::snapshot).collect()
    }

    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_expand_tree_first_row(&self) {
        if let Some(iter) = self.tree_store.iter_first() {
            self.expand_tree_row(&iter);
        }
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_tree_children(&self) -> Vec<String> {
        let mut names = Vec::new();
        if let Some(first) = self.tree_store.iter_first() {
            if let Some(child) = self.tree_store.iter_children(Some(&first)) {
                loop {
                    if let Ok(name) = self.tree_store.value(&child, 1).get::<String>() {
                        names.push(name);
                    }
                    if !self.tree_store.iter_next(&child) {
                        break;
                    }
                }
            }
        }
        names
    }

    // --- Hidden test surface (tests/gtk_tests.rs) ---
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_pane_len(&self, second: bool) -> usize {
        self.pane(second).len()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_dual(&self) -> bool {
        self.dual.get()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_toggle_side_pane(&self) {
        self.toggle_side_pane();
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_sidebar_box(&self) -> GtkBox {
        self.sidebar_box.clone()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_search_entry(&self) -> SearchEntry {
        self.search_entry.clone()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_disk_bar(&self) -> gtk::LevelBar {
        self.disk_bar.clone()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_pane_page(&self, second: bool, index: usize) -> Option<BrowserPage> {
        self.pane(second).snapshot().into_iter().nth(index)
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_register(&self, state: &AppState) {
        state.windows.borrow_mut().push(self.clone());
    }

    fn apply_config_visibility(&self) {
        let config = self.state.config.borrow();
        let show_side_pane = config.show_side_pane && config.side_pane_mode != SidePaneMode::None;
        // Hide the whole Places box rather than squeezing the paned handle;
        // a 1px-wide pane stayed on screen and swallowed clicks.
        self.sidebar_box.set_visible(show_side_pane);
        self.apply_side_pane_mode();
        if show_side_pane {
            self.pane.set_position(config.side_pane_width);
        }
        self.location.set_visible(config.show_location_bar);
        self.status_bar.set_visible(config.show_statusbar);
        for button in [&self.back, &self.forward, &self.up] {
            button.set_visible(config.show_toolbar);
        }
        for pane in &self.panes {
            pane.sync_tabs_visibility(config.show_tabs);
            for page in pane.snapshot() {
                page.apply_config_visibility();
            }
        }
    }

    fn show_search(&self) {
        // The search field lives in the side pane; if the pane is
        // hidden, bring it back so Ctrl+F always lands somewhere.
        if !self.sidebar_box.is_visible() {
            self.state.config.borrow_mut().show_side_pane = true;
            self.state.save_config();
            self.apply_config_visibility();
        }
        self.search_entry.grab_focus();
        self.search_entry.select_region(0, -1);
    }

    fn hide_search(&self) {
        if let Some(page) = self.active_page() {
            page.search_mode.set(false);
            page.search_pattern.borrow_mut().take();
            page.update_title();
        }
    }

    fn selected_page(&self) -> Option<(BrowserPage, Vec<PathBuf>)> {
        let page = self.active_page()?;
        let paths = page.selected_paths();
        Some((page, paths))
    }
}

fn add_column(view: &TreeView, title: &str, icon_column: i32, text_column: i32, expand: bool) {
    let column = TreeViewColumn::new();
    column.set_title(title);
    column.set_expand(expand);
    column.set_resizable(true);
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

fn dispatch_ipc_request(state: &AppState, request: IpcRequest) {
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
        if path.is_relative() {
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
