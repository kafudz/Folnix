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
        DestDefaults, DialogFlags, Entry, EntryIconPosition, HeaderBar, IconSize, IconView, Label,
        ListStore, Notebook, Orientation, Paned, PolicyType, ReliefStyle, ResponseType,
        ScrolledWindow, SearchEntry, SelectionMode, ShadowType, Stack, TreePath, TreeView,
        TreeViewColumn,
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
const SIDEBAR_ICON_PX: i32 = 20;
const ICON_ZOOM_MIN: i32 = -4;
const ICON_ZOOM_MAX: i32 = 4;
const ICON_ZOOM_STEP: i32 = 16;

type ThumbnailCache = Rc<RefCell<HashMap<PathBuf, (Option<SystemTime>, i32, gdk_pixbuf::Pixbuf)>>>;

const APP_CSS: &str = r#"
headerbar {
    min-height: 36px;
    padding: 0 4px;
}
headerbar button {
    min-height: 26px;
    min-width: 26px;
    padding: 1px 4px;
}
#pcmanfm-rs-location {
    min-height: 28px;
    margin: 2px 6px;
}
#pcmanfm-rs-sidebar {
    background-color: @theme_bg_color;
}
#pcmanfm-rs-statusbar {
    border-top: 1px solid alpha(@theme_fg_color, 0.18);
}
#pcmanfm-rs-transfer {
    background-color: @theme_bg_color;
    border: 1px solid alpha(@theme_fg_color, 0.22);
    border-radius: 10px;
    box-shadow: 0 6px 20px alpha(black, 0.35);
    padding: 10px 14px;
}
#pcmanfm-rs-sidebar treeview {
    padding: 4px 4px;
}
#pcmanfm-rs-sidebar treeview:hover {
    background-color: alpha(@theme_fg_color, 0.06);
}
#pcmanfm-rs-status {
    min-height: 24px;
    padding: 1px 8px;
    color: @theme_fg_color;
}
.icon-view {
    padding: 8px;
}
#pcmanfm-rs-sidebar treeview.view:selected,
#pcmanfm-rs-sidebar treeview.view:selected:focus,
#pcmanfm-rs-sidebar treeview:selected,
#pcmanfm-rs-sidebar treeview:selected:focus {
    background-color: shade(@theme_bg_color, 0.5);
    color: @theme_fg_color;
}
menu {
    padding: 4px;
}
menuitem {
    padding: 4px 8px;
    border-radius: 6px;
}
"#;

/// Entry point used by `main.rs`.  Returns an error string only for failures
/// that happen before the GTK event loop can present its own dialog.
mod actions;
mod icons;
mod preferences;
mod sidebar;
mod tabs;

use self::{actions::*, icons::*, preferences::*, sidebar::*, tabs::BrowserPage};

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
        .application_id("org.pcmanfm.Rs")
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

    let program = env::args().next().unwrap_or_else(|| "pcmanfm-rs".into());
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
struct AppState {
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
                eprintln!("pcmanfm-rs: cannot start single-instance socket: {error}");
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
            eprintln!("pcmanfm-rs: cannot save configuration: {error}");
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
struct MainWindow {
    state: AppState,
    window: ApplicationWindow,
    notebook: Notebook,
    pages: Rc<RefCell<Vec<BrowserPage>>>,
    status: Label,
    back: Button,
    forward: Button,
    up: Button,
    location: Entry,
    menu_button: Button,
    search_button: Button,
    search_entry: SearchEntry,
    search_popover: gtk::Popover,
    disk_status: Label,
    sidebar: TreeView,
    sidebar_box: GtkBox,
    sidebar_store: ListStore,
    pane: Paned,
    status_bar: GtkBox,
    volume_monitor: gio::VolumeMonitor,
    transfer_bar: gtk::ProgressBar,
    transfer_card: GtkBox,
    transfer_title: Label,
    transfer_detail: Label,
}

impl MainWindow {
    fn new(state: AppState) -> Self {
        let config = state.config.borrow();
        let window = ApplicationWindow::builder()
            .application(&state.app)
            .title("PCManFM Rs")
            .default_width(config.window_width)
            .default_height(config.window_height)
            .build();
        if config.window_position_saved {
            window.move_(config.window_x, config.window_y);
        }
        if config.window_maximized {
            window.maximize();
        }

        let header = HeaderBar::new();
        header.set_show_close_button(true);
        // Only keep the close button: minimize and maximize are not useful
        // for this single-window file manager.
        header.set_decoration_layout(Some(":close"));
        window.set_titlebar(Some(&header));

        // The location entry takes the place of the window title so the
        // address bar sits in the title area, browser-style.
        let location = Entry::new();
        location.set_widget_name("pcmanfm-rs-location");
        location.set_icon_from_icon_name(EntryIconPosition::Primary, Some("folder"));
        location.set_icon_tooltip_text(EntryIconPosition::Primary, Some("Current location"));
        location.set_placeholder_text(Some("Location"));
        location.set_width_chars(48);
        location.set_hexpand(true);
        header.set_custom_title(Some(&location));

        let menu_button = toolbar_button("open-menu-symbolic", "Menu");
        header.pack_start(&menu_button);

        let back = toolbar_button("go-previous-symbolic", "Back (Alt+Left)");
        let forward = toolbar_button("go-next-symbolic", "Forward (Alt+Right)");
        let up = toolbar_button("go-up-symbolic", "Up (Alt+Up)");
        header.pack_start(&back);
        header.pack_start(&forward);
        header.pack_start(&up);

        let search_button = toolbar_button("edit-find-symbolic", "Find files (Ctrl+F)");
        let search_entry = SearchEntry::new();
        search_entry.set_widget_name("pcmanfm-rs-search");
        search_entry.set_placeholder_text(Some("Search…"));
        search_entry.set_width_chars(32);
        let search_popover = gtk::Popover::new(Some(&search_button));
        search_popover.set_position(gtk::PositionType::Bottom);
        search_popover.add(&search_entry);
        search_entry.show_all();
        // Find Files sits with the navigation buttons, left of the
        // address bar (instead of at the far right of the header).
        header.pack_start(&search_button);

        let sidebar_store = ListStore::new(&[
            gdk_pixbuf::Pixbuf::static_type(),
            glib::Type::STRING,
            glib::Type::STRING,
        ]);
        let sidebar = TreeView::with_model(&sidebar_store);
        sidebar.set_headers_visible(false);
        sidebar.set_enable_search(false);
        // TreeView only emits `row-activated` on a double-click by default,
        // which made the Places panel feel dead.  Navigate on a single click.
        sidebar.set_activate_on_single_click(true);
        sidebar.set_hover_selection(false);
        sidebar.set_can_focus(true);
        sidebar.add_events(gdk::EventMask::BUTTON_PRESS_MASK | gdk::EventMask::BUTTON_RELEASE_MASK);
        let sidebar_column = TreeViewColumn::new();
        let sidebar_icon = CellRendererPixbuf::new();
        glib::object::ObjectExt::set_property(&sidebar_icon, "xpad", 6u32);
        glib::object::ObjectExt::set_property(&sidebar_icon, "ypad", 5u32);
        gtk::prelude::CellLayoutExt::pack_start(&sidebar_column, &sidebar_icon, false);
        gtk::prelude::CellLayoutExt::add_attribute(&sidebar_column, &sidebar_icon, "pixbuf", 0);
        let sidebar_text = CellRendererText::new();
        sidebar_text.set_ellipsize(pango::EllipsizeMode::End);
        glib::object::ObjectExt::set_property(&sidebar_text, "xpad", 4u32);
        glib::object::ObjectExt::set_property(&sidebar_text, "ypad", 5u32);
        gtk::prelude::CellLayoutExt::pack_start(&sidebar_column, &sidebar_text, true);
        gtk::prelude::CellLayoutExt::add_attribute(&sidebar_column, &sidebar_text, "text", 1);
        sidebar.append_column(&sidebar_column);

        let sidebar_scroll =
            ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        sidebar_scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
        sidebar_scroll.set_shadow_type(ShadowType::None);
        sidebar_scroll.add(&sidebar);
        let sidebar_box = GtkBox::new(Orientation::Vertical, 0);
        // Name the box (not the treeview) so the background spans the full
        // height even when the treeview is shorter than the pane.
        sidebar_box.set_widget_name("pcmanfm-rs-sidebar");
        sidebar_box.pack_start(&sidebar_scroll, true, true, 0);

        let notebook = Notebook::new();
        notebook.set_scrollable(true);
        notebook.set_show_border(false);
        notebook.set_widget_name("pcmanfm-rs-notebook");

        let pane = Paned::new(Orientation::Horizontal);
        // The wide handle is the only visible divider: a themed separator
        // spanning the full height, with a generous grab area.
        pane.set_wide_handle(true);
        pane.pack1(&sidebar_box, false, false);
        pane.pack2(&notebook, true, false);
        pane.set_position(config.side_pane_width);

        let status = Label::new(Some("Ready"));
        status.set_halign(Align::Start);
        status.set_ellipsize(pango::EllipsizeMode::End);
        status.set_widget_name("pcmanfm-rs-status");
        let disk_status = Label::new(None);
        disk_status.set_halign(Align::End);
        disk_status.set_ellipsize(pango::EllipsizeMode::End);
        disk_status.set_widget_name("pcmanfm-rs-disk-status");
        disk_status.style_context().add_class("dim-label");
        // Floating transfer indicator: a compact card overlaid at the
        // bottom-right of the main pane while copy/paste/compress/extract
        // operations run.
        let transfer_title = Label::new(Some("Copying"));
        transfer_title.set_halign(Align::Start);
        let transfer_detail = Label::new(None);
        transfer_detail.set_halign(Align::Start);
        transfer_detail.set_ellipsize(pango::EllipsizeMode::End);
        transfer_detail.set_max_width_chars(38);
        transfer_detail.style_context().add_class("dim-label");
        let transfer_bar = gtk::ProgressBar::new();
        transfer_bar.set_show_text(false);
        transfer_bar.set_size_request(260, -1);

        let transfer_card = GtkBox::new(Orientation::Vertical, 6);
        transfer_card.set_widget_name("pcmanfm-rs-transfer");
        transfer_card.set_halign(Align::End);
        transfer_card.set_valign(Align::End);
        transfer_card.set_margin_end(12);
        transfer_card.set_margin_bottom(12);
        transfer_card.pack_start(&transfer_title, false, false, 0);
        transfer_card.pack_start(&transfer_detail, false, false, 0);
        transfer_card.pack_start(&transfer_bar, false, false, 0);
        transfer_card.set_visible(false);

        let overlay = gtk::Overlay::new();
        overlay.add(&pane);
        overlay.add_overlay(&transfer_card);

        let status_bar = GtkBox::new(Orientation::Horizontal, 0);
        status_bar.set_widget_name("pcmanfm-rs-statusbar");
        status_bar.pack_start(&status, true, true, 0);
        status_bar.pack_end(&disk_status, false, false, 0);

        let content = GtkBox::new(Orientation::Vertical, 0);
        content.pack_start(&overlay, true, true, 0);
        content.pack_end(&status_bar, false, false, 0);
        window.add(&content);
        drop(config);

        let main_window = Self {
            state,
            window,
            notebook,
            pages: Rc::new(RefCell::new(Vec::new())),
            status,
            back,
            forward,
            up,
            location,
            menu_button,
            search_button,
            search_entry,
            search_popover,
            disk_status,
            sidebar,
            sidebar_box,
            sidebar_store,
            pane,
            status_bar,
            volume_monitor: gio::VolumeMonitor::get(),
            transfer_bar,
            transfer_card,
            transfer_title,
            transfer_detail,
        };

        main_window.connect_signals();
        main_window.load_sidebar();
        main_window.window.show_all();
        // show_all() unhides every descendant; the transfer bar must start
        // (and stay) hidden until an operation actually runs.
        main_window.transfer_card.set_visible(false);
        main_window.apply_config_visibility();
        main_window
    }

    fn connect_signals(&self) {
        let this = self.clone();
        self.back.connect_clicked(move |_| {
            if let Some(page) = this.active_page() {
                page.go_back();
            }
        });

        let this = self.clone();
        self.forward.connect_clicked(move |_| {
            if let Some(page) = this.active_page() {
                page.go_forward();
            }
        });

        let this = self.clone();
        self.up.connect_clicked(move |_| {
            if let Some(page) = this.active_page() {
                page.go_up();
            }
        });

        let this = self.clone();
        self.location.connect_activate(move |entry| {
            let text = entry.text().to_string();
            let text = text.trim();
            if text.is_empty() {
                return;
            }
            if let Some(rest) = text
                .strip_prefix("remote:")
                .or_else(|| text.strip_prefix("sftp://"))
                .or_else(|| text.strip_prefix("ftp://"))
                .or_else(|| text.strip_prefix("smb://"))
                .or_else(|| text.strip_prefix("dav://"))
                .or_else(|| text.strip_prefix("davs://"))
                .or_else(|| text.strip_prefix("nfs://"))
            {
                let uri = if text.starts_with("remote:") {
                    format!("sftp://{rest}")
                } else {
                    text.to_owned()
                };
                mount_remote_uri(&uri, &this.window);
                return;
            }
            let path = bookmarks::uri_to_path(text).unwrap_or_else(|| PathBuf::from(text));
            if let Some(page) = this.active_page() {
                page.navigate_to(path, true);
            }
        });

        let this = self.clone();
        self.notebook.connect_switch_page(move |_, _, _| {
            this.on_page_switch();
        });

        let this = self.clone();
        self.pane.connect_button_release_event(move |pane, _| {
            let position = pane.position();
            if position > 40 {
                this.state.config.borrow_mut().side_pane_width = position;
                this.state.save_config();
            }
            glib::Propagation::Proceed
        });

        let this = self.clone();
        self.sidebar.connect_row_activated(move |view, path, _| {
            let model = match view.model() {
                Some(model) => model,
                None => return,
            };
            let Some(iter) = model.iter(path) else { return };
            let uri = model.value(&iter, 2).get::<String>().unwrap_or_default();
            if uri.starts_with(VOLUME_URI_PREFIX) {
                if let Some(volume) = find_volume_by_uri(&uri) {
                    this.mount_volume(volume);
                }
                return;
            }
            if let Some(path) = bookmarks::uri_to_path(&uri) {
                if let Some(page) = this.active_page() {
                    page.navigate_to(path, true);
                }
            }
        });

        let this = self.clone();
        self.sidebar.connect_button_press_event(move |view, event| {
            if event.button() != 3 {
                return glib::Propagation::Proceed;
            }
            let (x, y) = event.position();
            let Some((Some(tree_path), _, _, _)) = view.path_at_pos(x as i32, y as i32) else {
                return glib::Propagation::Proceed;
            };
            // Mark the clicked place so the menu target is visible.
            view.selection().select_path(&tree_path);
            let Some(model) = view.model() else {
                return glib::Propagation::Proceed;
            };
            let Some(iter) = model.iter(&tree_path) else {
                return glib::Propagation::Proceed;
            };
            let uri = model.value(&iter, 2).get::<String>().unwrap_or_default();
            if uri.starts_with(VOLUME_URI_PREFIX) {
                let Some(volume) = find_volume_by_uri(&uri) else {
                    return glib::Propagation::Proceed;
                };
                let menu = gtk::Menu::new();
                if volume.can_mount() {
                    let item = menu_item("Mount", "");
                    let this_mount = this.clone();
                    let vol = volume.clone();
                    item.connect_activate(move |_| this_mount.mount_volume(vol.clone()));
                    menu.append(&item);
                }
                if volume.can_eject() {
                    let item = menu_item("Safely Remove", "");
                    let this_eject = this.clone();
                    let vol = volume.clone();
                    item.connect_activate(move |_| this_eject.eject_volume(vol.clone()));
                    menu.append(&item);
                }
                menu.show_all();
                menu.popup_easy(event.button(), event.time());
                return glib::Propagation::Stop;
            }
            let Some(target) = bookmarks::uri_to_path(&uri) else {
                return glib::Propagation::Proceed;
            };

            let menu = gtk::Menu::new();
            let open = menu_item("Open", "Return");
            let this_open = this.clone();
            let open_target = target.clone();
            open.connect_activate(move |_| this_open.open_path(&open_target, false));
            menu.append(&open);

            let open_tab = menu_item("Open in New Tab", "");
            let this_open = this.clone();
            let tab_target = target.clone();
            open_tab.connect_activate(move |_| this_open.open_path(&tab_target, true));
            menu.append(&open_tab);

            let open_window = menu_item("Open in New Window", "");
            let this_open = this.clone();
            let window_target = target.clone();
            open_window.connect_activate(move |_| {
                this_open
                    .state
                    .open_paths(vec![window_target.clone()], true);
            });
            menu.append(&open_window);

            let in_trash = TrashContext::default().is_files_dir(&target);
            if !in_trash {
                menu.append(&gtk::SeparatorMenuItem::new());
                let paste = menu_item("Paste", "Ctrl+V");
                let this_paste = this.clone();
                let paste_target = target.clone();
                paste.connect_activate(move |_| {
                    if let Some(page) = this_paste.active_page() {
                        this_paste.paste_into(page, paste_target.clone());
                    }
                });
                menu.append(&paste);
            }

            if let Some(page) = this.active_page() {
                menu.append(&copy_path_submenu(page, Some(target.clone())));
            }

            menu.append(&gtk::SeparatorMenuItem::new());
            let properties = menu_item("Properties", "");
            let this_properties = this.clone();
            let properties_target = target.clone();
            properties.connect_activate(move |_| {
                crate::properties::show_properties(&this_properties.window, &properties_target);
            });
            menu.append(&properties);

            // Safely remove removable media and phones. Internal/system
            // mounts are deliberately not offered here.
            let monitor = gio::VolumeMonitor::get();
            if let Some(mount) = monitor
                .mounts()
                .into_iter()
                .find(|mount| mount.root().path().as_deref() == Some(target.as_path()))
            {
                let phone = mount_is_phone(&mount);
                let removable = mount
                    .drive()
                    .map(|drive| drive.is_removable())
                    .unwrap_or(false);
                if phone || removable {
                    if mount.can_eject() {
                        let item = menu_item("Safely Remove", "");
                        let this_eject = this.clone();
                        let m = mount.clone();
                        item.connect_activate(move |_| this_eject.eject_mount(m.clone()));
                        menu.append(&item);
                    } else if mount.can_unmount() {
                        // Unmounting is the safe disconnect for GVFS phone
                        // mounts (MTP/AFC), so label it the same way.
                        let label = if phone { "Safely Remove" } else { "Unmount" };
                        let item = menu_item(label, "");
                        let this_unmount = this.clone();
                        let m = mount.clone();
                        item.connect_activate(move |_| this_unmount.unmount_mount(m.clone()));
                        menu.append(&item);
                    }
                }
            }

            if in_trash {
                menu.append(&gtk::SeparatorMenuItem::new());
                let empty = menu_item("Empty Trash", "");
                let this_empty = this.clone();
                empty.connect_activate(move |_| this_empty.empty_trash());
                menu.append(&empty);
            }

            menu.show_all();
            menu.popup_easy(event.button(), event.time());
            glib::Propagation::Stop
        });

        let this = self.clone();
        self.search_button.connect_clicked(move |_| {
            if this.search_popover.is_visible() {
                this.search_popover.popdown();
            } else {
                this.show_search();
            }
        });

        let this = self.clone();
        self.search_entry.connect_activate(move |entry| {
            if let Some(page) = this.active_page() {
                page.start_search(entry.text().to_string());
            }
            this.search_popover.popdown();
        });

        let this = self.clone();
        self.search_entry.connect_stop_search(move |_| {
            this.hide_search();
            if let Some(page) = this.active_page() {
                page.reload();
            }
        });

        let this = self.clone();
        self.window
            .connect_key_press_event(move |_, event| this.on_key_press(event));

        let this = self.clone();
        self.menu_button
            .connect_clicked(move |button| this.show_main_menu(button));

        let this = self.clone();
        self.window.connect_delete_event(move |window, _| {
            this.state.save_window_state(window);
            this.state.save_config();
            glib::Propagation::Proceed
        });

        let this = self.clone();
        self.window.connect_destroy(move |window| {
            for page in this.pages.borrow().iter() {
                page.stop_directory_watch();
                page.cancel_scan();
                page.generation.set(page.generation.get().wrapping_add(1));
            }
            this.state.save_window_state(window);
            if let Some(page) = this.active_page() {
                let path = page.path.borrow().to_string_lossy().into_owned();
                let _ = this
                    .state
                    .config
                    .borrow_mut()
                    .set("ui", "last_folder", &path);
            }
            this.state.save_config();
            this.state
                .windows
                .borrow_mut()
                .retain(|candidate| candidate.window != this.window);
        });

        self.setup_sidebar_drop();
        self.connect_volume_monitor();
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

    fn apply_config_visibility(&self) {
        let config = self.state.config.borrow();
        let show_side_pane = config.show_side_pane && config.side_pane_mode != SidePaneMode::None;
        // Hide the whole Places box rather than squeezing the paned handle;
        // a 1px-wide pane stayed on screen and swallowed clicks.
        self.sidebar_box.set_visible(show_side_pane);
        if show_side_pane {
            self.pane.set_position(config.side_pane_width);
        }
        self.location.set_visible(config.show_location_bar);
        self.status_bar.set_visible(config.show_statusbar);
        for button in [&self.back, &self.forward, &self.up, &self.search_button] {
            button.set_visible(config.show_toolbar);
        }
        if !config.show_toolbar {
            self.search_popover.popdown();
        }
        self.notebook
            .set_show_tabs(config.show_tabs || self.pages.borrow().len() > 1);
        for page in self.pages.borrow().iter() {
            page.apply_config_visibility();
        }
    }

    fn show_search(&self) {
        self.search_popover.popup();
        self.search_entry.grab_focus();
        self.search_entry.select_region(0, -1);
    }

    fn hide_search(&self) {
        self.search_popover.popdown();
        if let Some(page) = self.active_page() {
            page.search_mode.set(false);
            page.search_pattern.borrow_mut().take();
            page.update_title();
        }
    }

    fn show_main_menu(&self, button: &Button) {
        let menu = gtk::Menu::new();
        let page = self.active_page();

        if page.as_ref().map(BrowserPage::in_trash).unwrap_or(false) {
            let restore = menu_item("Restore from Trash", "");
            let this = self.clone();
            restore.connect_activate(move |_| this.restore_selection());
            menu.append(&restore);
            menu.append(&gtk::SeparatorMenuItem::new());
        }

        let side_pane = gtk::CheckMenuItem::with_label("Show Side Pane");
        side_pane.set_active(self.state.config.borrow().show_side_pane);
        let this = self.clone();
        side_pane.connect_activate(move |item| {
            this.state.config.borrow_mut().show_side_pane = item.is_active();
            this.state.save_config();
            this.apply_config_visibility();
        });
        menu.append(&side_pane);
        menu.append(&gtk::SeparatorMenuItem::new());

        let bookmark = menu_item("Add Bookmark", "");
        let this = self.clone();
        bookmark.connect_activate(move |_| {
            if let Some(page) = this.active_page() {
                let path = page.path.borrow().clone();
                let label = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty());
                let mut bookmarks = this.state.bookmarks.borrow_mut();
                if bookmarks.add(path, label) {
                    let _ = bookmarks.save();
                    drop(bookmarks);
                    this.rebuild_sidebar();
                }
            }
        });
        menu.append(&bookmark);

        let preferences = menu_item("Preferences", "");
        let this = self.clone();
        preferences.connect_activate(move |_| {
            // Open after the menu has popped down so the menu's grab cannot
            // swallow clicks on the modal dialog.
            let state = this.state.clone();
            let window = this.window.clone();
            glib::idle_add_local_once(move || state.show_preferences(Some(&window)));
        });
        menu.append(&preferences);

        let about = menu_item("About", "");
        let this = self.clone();
        about.connect_activate(move |_| {
            let window = this.window.clone();
            glib::idle_add_local_once(move || crate::dialogs::show_about(&window));
        });
        menu.append(&about);
        menu.append(&gtk::SeparatorMenuItem::new());

        let remote = menu_item("Connect to Remote Folder…", "");
        let this = self.clone();
        remote.connect_activate(move |_| {
            let window = this.window.clone();
            glib::idle_add_local_once(move || show_connect_remote(&window));
        });
        menu.append(&remote);

        let find = menu_item("Find Files…", "Ctrl+F");
        let this = self.clone();
        find.connect_activate(move |_| this.show_search());
        menu.append(&find);

        let reload = menu_item("Reload", "F5");
        let this = self.clone();
        reload.connect_activate(move |_| {
            if let Some(page) = this.active_page() {
                page.reload();
            }
        });
        menu.append(&reload);

        let quit = menu_item("Quit", "Ctrl+Q");
        let this = self.clone();
        quit.connect_activate(move |_| this.state.app.quit());
        menu.append(&quit);

        menu.show_all();
        // Anchor the menu's right edge to the button's right edge so the
        // popup tucks neatly under the hamburger instead of hanging left.
        menu.popup_at_widget(
            button,
            gdk::Gravity::SouthEast,
            gdk::Gravity::NorthEast,
            None,
        );
        let _ = button;
    }

    fn on_key_press(&self, event: &gdk::EventKey) -> glib::Propagation {
        let key = event.keyval();
        let state = event.state();
        let control = state.contains(gdk::ModifierType::CONTROL_MASK);
        let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
        let alt = state.contains(gdk::ModifierType::MOD1_MASK);
        let focus_is_entry = self
            .window
            .focused_widget()
            .map(|widget| widget.is::<Entry>())
            .unwrap_or(false);

        use gdk::keys::constants as keyname;
        if control && key == keyname::l {
            if let Some(page) = self.active_page() {
                page.location.grab_focus();
                page.location.select_region(0, -1);
            }
            return glib::Propagation::Stop;
        }
        if control && key == keyname::f {
            self.show_search();
            return glib::Propagation::Stop;
        }
        if control && (key == keyname::plus || key == keyname::equal || key == keyname::KP_Add) {
            if let Some(page) = self.active_page() {
                page.set_zoom(page.zoom.get() + 1);
            }
            return glib::Propagation::Stop;
        }
        if control && (key == keyname::minus || key == keyname::KP_Subtract) {
            if let Some(page) = self.active_page() {
                page.set_zoom(page.zoom.get() - 1);
            }
            return glib::Propagation::Stop;
        }
        if control && (key == keyname::_0 || key == keyname::KP_0) {
            if let Some(page) = self.active_page() {
                page.set_zoom(0);
            }
            return glib::Propagation::Stop;
        }
        if control && key == keyname::q {
            self.state.app.quit();
            return glib::Propagation::Stop;
        }
        if focus_is_entry {
            return glib::Propagation::Proceed;
        }

        if control && key == keyname::h {
            if let Some(page) = self.active_page() {
                page.set_hidden(!page.hidden.get());
            }
            return glib::Propagation::Stop;
        }
        if control && shift && key == keyname::n {
            self.new_folder();
            return glib::Propagation::Stop;
        }
        if control && key == keyname::t {
            let path = self
                .active_page()
                .map(|page| page.path.borrow().clone())
                .unwrap_or_else(home_dir);
            self.add_tab(path);
            return glib::Propagation::Stop;
        }
        if control && key == keyname::w {
            if let Some(page) = self.active_page() {
                self.close_page(&page);
            }
            return glib::Propagation::Stop;
        }
        if control && key == keyname::n {
            self.state.open_paths(vec![home_dir()], true);
            return glib::Propagation::Stop;
        }
        if control && shift && (key == keyname::c || key == keyname::C) {
            self.copy_selection_paths(false);
            return glib::Propagation::Stop;
        }
        if control && alt && (key == keyname::c || key == keyname::C) {
            self.copy_selection_paths(true);
            return glib::Propagation::Stop;
        }
        if control && key == keyname::c {
            self.copy_selection();
            return glib::Propagation::Stop;
        }
        if control && key == keyname::x {
            self.cut_selection();
            return glib::Propagation::Stop;
        }
        if control && key == keyname::v {
            self.paste_selection();
            return glib::Propagation::Stop;
        }
        if control && key == keyname::a {
            if let Some(page) = self.active_page() {
                page.select_all();
            }
            return glib::Propagation::Stop;
        }
        if alt && key == keyname::Left {
            if let Some(page) = self.active_page() {
                page.go_back();
            }
            return glib::Propagation::Stop;
        }
        if alt && key == keyname::Right {
            if let Some(page) = self.active_page() {
                page.go_forward();
            }
            return glib::Propagation::Stop;
        }
        if alt && key == keyname::Up {
            if let Some(page) = self.active_page() {
                page.go_up();
            }
            return glib::Propagation::Stop;
        }
        if key == keyname::F2 {
            self.rename_selection();
            return glib::Propagation::Stop;
        }
        if key == keyname::F5 || (control && key == keyname::r) {
            if let Some(page) = self.active_page() {
                page.reload();
            }
            return glib::Propagation::Stop;
        }
        if key == keyname::Delete {
            self.delete_selection(shift);
            return glib::Propagation::Stop;
        }
        if key == keyname::Return || key == keyname::KP_Enter {
            self.open_selection();
            return glib::Propagation::Stop;
        }
        if key == keyname::Escape {
            let was_searching = self
                .active_page()
                .map(|page| page.search_mode.get())
                .unwrap_or(false);
            self.hide_search();
            if was_searching {
                if let Some(page) = self.active_page() {
                    page.reload();
                }
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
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
        gtk::prelude::CellLayoutExt::pack_start(&column, &icon, false);
        gtk::prelude::CellLayoutExt::add_attribute(&column, &icon, "pixbuf", icon_column);
    }
    let text = CellRendererText::new();
    text.set_ellipsize(pango::EllipsizeMode::End);
    gtk::prelude::CellLayoutExt::pack_start(&column, &text, true);
    gtk::prelude::CellLayoutExt::add_attribute(&column, &text, "text", text_column);
    view.append_column(&column);
}

fn create_desktop_window(state: AppState) -> ApplicationWindow {
    let window = ApplicationWindow::builder()
        .application(&state.app)
        .title("PCManFM Desktop")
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

    if desktop_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&desktop_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                let icon = match entry.metadata() {
                    Ok(metadata) if metadata.is_dir() => {
                        load_theme_icon(&state.icon_theme, "folder", 48)
                            .unwrap_or_else(|| blank_pixbuf(48))
                    }
                    _ => load_theme_icon(&state.icon_theme, "text-x-generic", 48)
                        .unwrap_or_else(|| blank_pixbuf(48)),
                };
                let uri = bookmarks::path_to_uri(&path);
                store.insert_with_values(None, &[(0, &icon), (1, &name), (2, &uri)]);
            }
        }
    }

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
    let config = state.config.borrow();
    if let Some(wallpaper) = &config.wallpaper {
        if let Ok(pixbuf) = gdk_pixbuf::Pixbuf::from_file(wallpaper) {
            let image = gtk::Image::from_pixbuf(Some(&pixbuf));
            image.set_halign(Align::Fill);
            image.set_valign(Align::Fill);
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
        let path = std::env::temp_dir().join(format!(
            "pcmanfm-rs-ui-{tag}-{}-{stamp}",
            std::process::id()
        ));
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
        let dir = std::env::temp_dir().join(format!("pcmanfm-rs-thumbs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(!folder_prefers_thumbnails(&dir));

        fs::write(dir.join("one.png"), b"x").unwrap();
        fs::write(dir.join("two.jpg"), b"x").unwrap();
        fs::write(dir.join("notes.txt"), b"x").unwrap();
        assert!(folder_prefers_thumbnails(&dir));

        fs::remove_dir_all(&dir).unwrap();
    }
}
