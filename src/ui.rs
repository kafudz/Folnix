//! GTK 3 file-manager shell.
//!
//! The GUI intentionally uses the same model and file-operation modules as the
//! safe core.  Directory scans and recursive searches run on worker threads and
//! feed the GTK main loop through bounded, coalescing channels.  Large folders
//! are inserted into the view in small idle batches so opening a 100k-entry
//! directory does not freeze the toolkit.

#![allow(deprecated)] // glib 0.18's std-only channel is still the least intrusive option here.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use gtk::{
    gdk, gdk_pixbuf, gio, glib, pango,
    prelude::*,
    {
        Align, ApplicationWindow, Box as GtkBox, Button, CellRendererPixbuf, CellRendererText,
        DestDefaults, DialogFlags, Entry, EntryIconPosition, HeaderBar, IconSize, IconView, Label,
        ListStore, MessageDialog, MessageType, Notebook, Orientation, Paned, PolicyType,
        ReliefStyle, ResponseType, ScrolledWindow, SearchEntry, SelectionMode, ShadowType, Stack,
        TargetEntry, TargetFlags, TreePath, TreeView, TreeViewColumn,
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

const BATCH_SIZE: usize = 128;

/// Shared drag-and-drop target for moving files between views and Places.
const DND_URI_TARGET: &str = "text/uri-list";
const DND_TARGET_INFO: u32 = 0;
/// XDS direct-save target: a source app (GIMP, Emacs, ...) drags unsaved
/// content onto a folder and writes it to the path we advertise.
const DND_XDS_TARGET: &str = "XdndDirectSave0";
const DND_XDS_INFO: u32 = 1;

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
#pcmanfm-rs-sidebar treeview.view:selected,
#pcmanfm-rs-sidebar treeview.view:selected:focus,
#pcmanfm-rs-sidebar treeview:selected,
#pcmanfm-rs-sidebar treeview:selected:focus {
    background-color: shade(@theme_bg_color, 0.5);
    color: @theme_fg_color;
}
#pcmanfm-rs-status {
    min-height: 24px;
    padding: 1px 8px;
    color: @theme_fg_color;
}
.icon-view {
    padding: 8px;
}
.icon-view.view:selected,
.icon-view.view:selected:focus,
#pcmanfm-rs-sidebar treeview.view:selected,
#pcmanfm-rs-sidebar treeview.view:selected:focus {
    background-color: alpha(@theme_selected_bg_color, 0.35);
    box-shadow: inset 0 0 0 2px @theme_selected_bg_color;
    color: @theme_fg_color;
}
#pcmanfm-rs-list treeview.view:selected,
#pcmanfm-rs-list treeview.view:selected:focus,
#pcmanfm-rs-list treeview:selected,
#pcmanfm-rs-list treeview:selected:focus {
    background-color: alpha(@theme_selected_bg_color, 0.35);
    box-shadow: inset 0 0 0 2px @theme_selected_bg_color;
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
        let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
        let state = self.clone();
        receiver.attach(None, move |request: IpcRequest| {
            dispatch_ipc_request(&state, request);
            glib::ControlFlow::Continue
        });
        match IpcServer::bind(
            ipc::socket_path_for(std::process::id(), self.ipc_primary),
            move |request| {
                let _ = sender.send(request);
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
                show_error(None, "Desktop manager is not active.");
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
                Err(error) => show_error(None, &format!("Cannot open {}: {error}", path.display())),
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

            let in_trash = target == TrashContext::default().files_dir();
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
                show_properties(&this_properties.window, &properties_target);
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

    fn setup_sidebar_drop(&self) {
        // Request the drop data ourselves and call drag_finish exactly once in
        // drag-data-received. Including DestDefaults::DROP would make GTK call
        // drag_finish a second time after our handler, which double-frees the
        // drag context and crashes the process.
        self.sidebar.drag_dest_set(
            DestDefaults::MOTION | DestDefaults::HIGHLIGHT,
            &drop_targets(),
            gdk::DragAction::MOVE | gdk::DragAction::COPY,
        );

        self.sidebar
            .connect_drag_drop(move |view, context, x, y, time| {
                match view.drag_dest_find_target(context, None) {
                    Some(target) if target.name() == DND_XDS_TARGET => {
                        // XDS direct save onto a mounted place. Unmounted
                        // volumes have no path to advertise, so they
                        // refuse the drop (mount the drive first).
                        let prepared = (|| {
                            let Some((Some(tree_path), _, _, _)) = view.path_at_pos(x, y) else {
                                return None;
                            };
                            let model = view.model()?;
                            let iter = model.iter(&tree_path)?;
                            let uri = model.value(&iter, 2).get::<String>().ok()?;
                            let dest = bookmarks::uri_to_path(&uri)?;
                            xds_prepare(&context.source_window(), &dest).then_some(())
                        })()
                        .is_some();
                        if prepared {
                            view.drag_get_data(context, &target, time);
                        } else {
                            context.drag_finish(false, false, time);
                        }
                        true
                    }
                    Some(target) => {
                        view.drag_get_data(context, &target, time);
                        true
                    }
                    None => {
                        context.drag_finish(false, false, time);
                        true
                    }
                }
            });

        let state = self.state.clone();
        let this_drag = self.clone();
        self.sidebar
            .connect_drag_motion(move |view, context, x, y, time| {
                let action = if state.internal_drag.get() {
                    gdk::DragAction::MOVE
                } else {
                    gdk::DragAction::COPY
                };
                context.drag_status(action, time);
                // Mark the place under the pointer as the drop target and
                // name it in the status bar.
                if let Some((Some(tree_path), _, _, _)) = view.path_at_pos(x, y) {
                    view.selection().select_path(&tree_path);
                    if let Some(model) = view.model() {
                        if let Some(iter) = model.iter(&tree_path) {
                            let label = model.value(&iter, 1).get::<String>().unwrap_or_default();
                            let uri = model.value(&iter, 2).get::<String>().unwrap_or_default();
                            let target = if uri.starts_with(VOLUME_URI_PREFIX) {
                                label.clone()
                            } else {
                                label
                            };
                            if let Some(page) = this_drag.active_page() {
                                if page.is_active.get() {
                                    page.set_status(&format!("Drop into {target}…"));
                                }
                            }
                        }
                    }
                }
                true
            });

        let this = self.clone();
        self.sidebar.connect_drag_leave(move |_, _, _| {
            this.sync_sidebar_selection();
            if let Some(page) = this.active_page() {
                if page.is_active.get() {
                    page.update_status();
                }
            }
        });

        let this = self.clone();
        self.sidebar
            .connect_drag_data_received(move |view, context, x, y, data, info, time| {
                // Drop is over; restore the place that matches the open folder.
                this.sync_sidebar_selection();
                if info == DND_XDS_INFO {
                    match data.data().first().copied() {
                        Some(b'S') => {
                            if let Some(page) = this.active_page() {
                                page.reload();
                            }
                        }
                        Some(b'F') => xds_clear_target(&context.source_window()),
                        _ => {}
                    }
                    context.drag_finish(true, false, time);
                    return;
                }
                if info != DND_TARGET_INFO {
                    context.drag_finish(false, false, time);
                    return;
                }
                let paths: Vec<PathBuf> = data
                    .uris()
                    .iter()
                    .filter_map(|uri| bookmarks::uri_to_path(uri.as_str()))
                    .collect();
                if paths.is_empty() {
                    context.drag_finish(false, false, time);
                    return;
                }
                let Some((Some(tree_path), _, _, _)) = view.path_at_pos(x, y) else {
                    context.drag_finish(false, false, time);
                    return;
                };
                let Some(model) = view.model() else {
                    context.drag_finish(false, false, time);
                    return;
                };
                let Some(iter) = model.iter(&tree_path) else {
                    context.drag_finish(false, false, time);
                    return;
                };
                let uri = model.value(&iter, 2).get::<String>().unwrap_or_default();
                let copy = !this.state.internal_drag.get();
                // Finish the drag before showing any conflict prompt so an
                // external drag source is not left waiting on our dialog.
                context.drag_finish(true, false, time);
                if uri.starts_with(VOLUME_URI_PREFIX) {
                    // Unmounted drive: mount it, then deliver the drop.
                    if let Some(volume) = find_volume_by_uri(&uri) {
                        if let Some(page) = this.active_page() {
                            this.mount_volume_for_drop(volume, page, paths, copy);
                        }
                    }
                    return;
                }
                let Some(destination) = bookmarks::uri_to_path(&uri) else {
                    return;
                };
                // Defer the transfer until the drag context has released its
                // pointer grab; otherwise a modal conflict prompt can appear
                // with the grab still active and the app looks frozen.
                let page = this.active_page();
                glib::idle_add_local_once(move || {
                    if let Some(page) = page {
                        page.drop_paths(destination, paths, copy);
                    }
                });
            });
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

    fn active_page(&self) -> Option<BrowserPage> {
        let index = self.notebook.current_page()? as usize;
        self.pages.borrow().get(index).cloned()
    }

    fn open_path(&self, path: &Path, new_tab: bool) {
        let path = resolve_path(path);
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {
                if new_tab || self.pages.borrow().is_empty() {
                    self.add_tab(path);
                } else if let Some(page) = self.active_page() {
                    page.navigate_to(path, true);
                }
            }
            Ok(_) => launch_path(Some(&self.window), &path),
            Err(error) => show_error(
                Some(&self.window),
                &format!("Cannot open {}: {error}", path.display()),
            ),
        }
    }

    fn add_tab(&self, path: PathBuf) {
        let page = BrowserPage::new(
            self.state.clone(),
            self.window.clone(),
            self.status.clone(),
            self.disk_status.clone(),
            self.transfer_bar.clone(),
            self.transfer_card.clone(),
            self.transfer_title.clone(),
            self.transfer_detail.clone(),
            self.location.clone(),
            path.clone(),
        );
        let index = self.pages.borrow().len();
        let tab_label = gtk::Box::new(Orientation::Horizontal, 4);
        let tab_icon = gtk::Image::from_icon_name(Some("folder"), IconSize::Menu);
        tab_label.pack_start(&tab_icon, false, false, 0);
        let title = page.tab_label.clone();
        tab_label.pack_start(&title, true, true, 0);
        let close = Button::from_icon_name(Some("window-close-symbolic"), IconSize::Menu);
        close.set_relief(ReliefStyle::None);
        close.set_focus_on_click(false);
        close.set_tooltip_text(Some("Close tab"));
        close.style_context().add_class("flat");
        tab_label.pack_end(&close, false, false, 0);
        tab_label.show_all();

        self.notebook.append_page(&page.root, Some(&tab_label));
        page.root.show_all();
        // GtkStack drops the pre-map visible-child selection when the page
        // is first shown, so re-apply now that the stack is realized.
        page.apply_view_mode();
        self.pages.borrow_mut().push(page.clone());
        self.notebook.set_current_page(Some(index as u32));
        self.notebook.set_tab_reorderable(&page.root, true);
        self.notebook
            .set_show_tabs(self.state.config.borrow().show_tabs || self.pages.borrow().len() > 1);

        let this = self.clone();
        let page_for_close = page.clone();
        close.connect_clicked(move |_| {
            this.close_page(&page_for_close);
        });

        page.navigate_to(path, true);
        self.on_page_switch();
    }

    fn close_page(&self, page: &BrowserPage) {
        let index = {
            let pages = self.pages.borrow();
            pages
                .iter()
                .position(|candidate| candidate.root == page.root)
        };
        let Some(index) = index else { return };
        page.cancel_scan();
        page.generation.set(page.generation.get().wrapping_add(1));
        self.pages.borrow_mut().remove(index);
        self.notebook.remove_page(Some(index as u32));
        self.notebook
            .set_show_tabs(self.state.config.borrow().show_tabs || self.pages.borrow().len() > 1);
        if self.pages.borrow().is_empty() {
            self.window.close();
        } else {
            self.on_page_switch();
        }
    }

    fn on_page_switch(&self) {
        let current = self.notebook.current_page().unwrap_or(0) as usize;
        for (index, page) in self.pages.borrow().iter().enumerate() {
            page.is_active.set(index == current);
            if index == current {
                page.sync_location();
                page.show_status();
                page.update_title();
            }
        }
        self.sync_sidebar_selection();
        self.update_navigation_buttons();
        self.apply_config_visibility();
    }

    fn update_navigation_buttons(&self) {
        let Some(page) = self.active_page() else {
            self.back.set_sensitive(false);
            self.forward.set_sensitive(false);
            self.up.set_sensitive(false);
            return;
        };
        let history = page.history.borrow();
        let index = page.history_index.get();
        self.back.set_sensitive(index > 0);
        self.forward.set_sensitive(index + 1 < history.len());
        let current = page.path.borrow();
        self.up
            .set_sensitive(current.parent().is_some() && current.as_path() != Path::new("/"));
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

    fn rebuild_sidebar(&self) {
        self.load_sidebar();
    }

    /// Mount a volume, then open it. VolumeMonitor signals also refresh the
    /// sidebar; rebuilding here covers backends that don't emit them.
    fn mount_volume(&self, volume: gio::Volume) {
        let this = self.clone();
        let window = self.window.clone();
        let mounted = volume.clone();
        volume.mount(
            gio::MountMountFlags::NONE,
            None::<&gio::MountOperation>,
            gio::Cancellable::NONE,
            move |result| match result {
                Ok(()) => {
                    this.rebuild_sidebar();
                    if let Some(page) = this.active_page() {
                        if let Some(mount) = mounted.get_mount() {
                            if let Some(path) = mount.root().path() {
                                page.navigate_to(path, true);
                            }
                        }
                    }
                }
                Err(error) => show_error(Some(&window), &format!("Cannot mount device: {error}")),
            },
        );
    }

    /// If the active page is showing the removed mount, fall back home so the
    /// view doesn't sit on a path that no longer exists.
    fn leave_removed_mount(&self, root: Option<PathBuf>) {
        let Some(root) = root else {
            return;
        };
        if let Some(page) = self.active_page() {
            let current = page.path.borrow().clone();
            if current == root || current.starts_with(&root) {
                page.navigate_to(home_dir(), true);
            }
        }
    }

    fn eject_mount(&self, mount: gio::Mount) {
        let this = self.clone();
        let window = self.window.clone();
        let root = mount.root().path();
        mount.eject_with_operation(
            gio::MountUnmountFlags::NONE,
            None::<&gio::MountOperation>,
            gio::Cancellable::NONE,
            move |result| match result {
                Ok(()) => {
                    this.leave_removed_mount(root);
                    this.rebuild_sidebar();
                }
                Err(error) => show_error(
                    Some(&window),
                    &format!("Cannot safely remove device: {error}"),
                ),
            },
        );
    }

    fn unmount_mount(&self, mount: gio::Mount) {
        let this = self.clone();
        let window = self.window.clone();
        let root = mount.root().path();
        mount.unmount_with_operation(
            gio::MountUnmountFlags::NONE,
            None::<&gio::MountOperation>,
            gio::Cancellable::NONE,
            move |result| match result {
                Ok(()) => {
                    this.leave_removed_mount(root);
                    this.rebuild_sidebar();
                }
                Err(error) => show_error(Some(&window), &format!("Cannot unmount device: {error}")),
            },
        );
    }

    fn eject_volume(&self, volume: gio::Volume) {
        let this = self.clone();
        let window = self.window.clone();
        volume.eject_with_operation(
            gio::MountUnmountFlags::NONE,
            None::<&gio::MountOperation>,
            gio::Cancellable::NONE,
            move |result| match result {
                Ok(()) => this.rebuild_sidebar(),
                Err(error) => show_error(
                    Some(&window),
                    &format!("Cannot safely remove device: {error}"),
                ),
            },
        );
    }

    /// Mount an unmounted volume specifically to receive a drop: once
    /// mounted, deliver the paths to its root.
    fn mount_volume_for_drop(
        &self,
        volume: gio::Volume,
        page: BrowserPage,
        paths: Vec<PathBuf>,
        copy: bool,
    ) {
        let this = self.clone();
        let window = self.window.clone();
        let mounted = volume.clone();
        volume.mount(
            gio::MountMountFlags::NONE,
            None::<&gio::MountOperation>,
            gio::Cancellable::NONE,
            move |result| match result {
                Ok(()) => {
                    this.rebuild_sidebar();
                    if let Some(mount) = mounted.get_mount() {
                        if let Some(root) = mount.root().path() {
                            page.drop_paths(root, paths, copy);
                        }
                    }
                }
                Err(error) => show_error(Some(&window), &format!("Cannot mount device: {error}")),
            },
        );
    }

    fn load_sidebar(&self) {
        self.sidebar_store.clear();
        let home = home_dir();
        add_place(
            &self.sidebar_store,
            &self.state.icon_theme,
            "Home",
            &home,
            "user-home",
        );
        for (label, subdir, icon) in [
            ("Desktop", "Desktop", "user-desktop"),
            ("Documents", "Documents", "folder-documents"),
            ("Downloads", "Downloads", "folder-download"),
            ("Music", "Music", "folder-music"),
            ("Pictures", "Pictures", "folder-pictures"),
            ("Videos", "Videos", "folder-videos"),
            ("Public", "Public", "folder-publicshare"),
            ("Templates", "Templates", "folder-templates"),
        ] {
            let path = std::env::var_os(format!("XDG_{}", subdir.to_uppercase()))
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(subdir));
            if path.exists() {
                add_place(
                    &self.sidebar_store,
                    &self.state.icon_theme,
                    label,
                    &path,
                    icon,
                );
            }
        }
        add_place(
            &self.sidebar_store,
            &self.state.icon_theme,
            "File System",
            Path::new("/"),
            "drive-harddisk",
        );

        // Mounted volumes/devices (includes Android MTP when exposed as a GVFS
        // FUSE mount, e.g. /run/user/<uid>/gvfs/mtp:...).
        let monitor = gio::VolumeMonitor::get();
        let mut seen_paths: HashSet<PathBuf> = HashSet::new();
        let mut mount_volume_names: HashSet<String> = HashSet::new();
        // Some backends expose the same mount twice (a shadow mount with the
        // device name and a daemon mount named after the scheme, e.g. "mtp").
        // Sort scheme-named mounts last so dedupe-by-path keeps the
        // descriptive name ("SAMSUNG Android").
        let volumes: Vec<gio::Volume> = monitor.volumes().into_iter().collect();
        let mut mounts: Vec<gio::Mount> = monitor.mounts().into_iter().collect();
        mounts.sort_by_key(|mount| {
            let uri = mount.root().uri().to_string();
            let scheme = uri.split(':').next().unwrap_or("");
            mount.name().as_str() == scheme
        });
        for mount in mounts {
            let Some(path) = mount.root().path() else {
                continue;
            };
            if !path.exists() || !seen_paths.insert(path.clone()) {
                continue;
            }
            // Skip locations already represented by the built-in places.
            if sidebar_contains(&self.sidebar_store, &path) {
                continue;
            }
            // Daemon mounts are named after their scheme ("mtp") and may
            // have no backing volume object; the corresponding proxy
            // volume (e.g. "SAMSUNG Android") is then matched by name
            // against the mount URI, and recorded for dedupe below.
            let mut name = mount.name().to_string();
            let uri = mount.root().uri().to_string();
            if name == uri.split(':').next().unwrap_or("") {
                let matched = mount.volume().or_else(|| {
                    volumes
                        .iter()
                        .find(|vol| {
                            let needle = vol.name().replace(' ', "_").to_lowercase();
                            !needle.is_empty() && uri.to_lowercase().contains(&needle)
                        })
                        .cloned()
                });
                if let Some(volume) = matched {
                    mount_volume_names.insert(volume.name().to_string());
                    name = volume.name().to_string();
                }
            } else if let Some(volume) = mount.volume() {
                mount_volume_names.insert(volume.name().to_string());
            }
            let icon = mount_icon_name(&mount);
            add_place(
                &self.sidebar_store,
                &self.state.icon_theme,
                &name,
                &path,
                &icon,
            );
        }

        // Unmounted removable volumes (USB sticks, phones not yet mounted):
        // listed so they can be mounted from the sidebar. Fixed internal
        // disks are left to their built-in places above.
        let mut seen_volumes: HashSet<String> = HashSet::new();
        for volume in volumes {
            // Skip volumes already represented by a mounted entry above
            // (some backends expose parallel volume objects whose
            // get_mount() stays None even while mounted).
            if volume.get_mount().is_some()
                || mount_volume_names.contains(&volume.name().to_string())
                || !volume.can_mount()
            {
                continue;
            }
            // Some backends (e.g. GVFS MTP) report a drive that doesn't
            // flag itself removable; an eject-capable volume is also a
            // safe bet for "removable media worth listing".
            let removable = match volume.drive() {
                Some(drive) => drive.is_removable() || volume.can_eject(),
                None => true,
            };
            if !removable {
                continue;
            }
            let uri = volume_uri(&volume);
            if !seen_volumes.insert(uri.clone()) {
                continue;
            }
            let name = volume.name().to_string();
            let icon = volume_icon_name(&volume);
            add_place_uri(
                &self.sidebar_store,
                &self.state.icon_theme,
                &name,
                &uri,
                &icon,
            );
        }

        let trash = TrashContext::default();
        let trash_path = trash.files_dir();
        if trash_path.exists() {
            // Prefer the full-trash icon when there is anything inside. Fall
            // back to the empty icon when the theme does not ship the variant.
            let full = fs::read_dir(&trash_path)
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(false);
            let icon = if full
                && load_theme_icon(&self.state.icon_theme, "user-trash-full", SIDEBAR_ICON_PX)
                    .is_some()
            {
                "user-trash-full"
            } else {
                "user-trash"
            };
            add_place(
                &self.sidebar_store,
                &self.state.icon_theme,
                "Trash",
                &trash_path,
                icon,
            );
        }

        let bookmarks = self.state.bookmarks.borrow();
        for bookmark in &bookmarks.entries {
            if sidebar_contains(&self.sidebar_store, &bookmark.path) {
                continue;
            }
            add_place(
                &self.sidebar_store,
                &self.state.icon_theme,
                &bookmark.display_label(),
                &bookmark.path,
                "folder-bookmark",
            );
        }
        drop(bookmarks);
        self.sync_sidebar_selection();
    }

    /// Highlight the sidebar entry matching the active folder, if any.
    fn sync_sidebar_selection(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        let uri = bookmarks::path_to_uri(&page.path.borrow());
        let count = self.sidebar_store.iter_n_children(None);
        for index in 0..count.max(0) {
            let Some(iter) = self.sidebar_store.iter_nth_child(None, index) else {
                break;
            };
            if self
                .sidebar_store
                .value(&iter, 2)
                .get::<String>()
                .ok()
                .as_deref()
                == Some(uri.as_str())
            {
                if let Some(path) = self.sidebar_store.path(&iter) {
                    self.sidebar.selection().select_path(&path);
                }
                return;
            }
        }
        self.sidebar.selection().unselect_all();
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
            glib::idle_add_local_once(move || show_about(&window));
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

    fn copy_selection(&self) {
        if let Some((page, paths)) = self.selected_page() {
            if !paths.is_empty() {
                self.state.clipboard.borrow_mut().paths = paths.clone();
                self.state.clipboard.borrow_mut().cut = false;
                set_clipboard_paths(&page.window, &paths);
                page.set_status(&format!("Copied {} item(s)", paths.len()));
            }
        }
    }

    /// Copy the selected paths (or the open folder when nothing is selected)
    /// as plain text, or as URIs when `as_uri` is set.
    fn copy_selection_paths(&self, as_uri: bool) {
        let Some(page) = self.active_page() else {
            return;
        };
        let mut paths = page.selected_paths();
        if paths.is_empty() {
            paths = vec![page.path.borrow().clone()];
        }
        page.copy_paths_to_clipboard(&paths, as_uri);
    }

    fn cut_selection(&self) {
        if let Some((page, paths)) = self.selected_page() {
            if !paths.is_empty() {
                self.state.clipboard.borrow_mut().paths = paths.clone();
                self.state.clipboard.borrow_mut().cut = true;
                set_clipboard_paths(&page.window, &paths);
                page.set_status(&format!("Cut {} item(s)", paths.len()));
            }
        }
    }

    fn paste_selection(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        let destination = page.path.borrow().clone();
        self.paste_into(page, destination);
    }

    /// Paste into an explicit folder, so a right-click on a directory can
    /// target that directory instead of the currently open one.
    fn paste_into(&self, page: BrowserPage, destination: PathBuf) {
        if !destination.is_dir() {
            page.set_status(&format!("{} is not a folder", destination.display()));
            return;
        }
        let mut clipboard = self.state.clipboard.borrow().clone();
        if clipboard.paths.is_empty() {
            let clipboard_widget = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
            if let Some(text) = clipboard_widget.wait_for_text() {
                clipboard.paths = text
                    .lines()
                    .filter_map(|line| bookmarks::uri_to_path(line.trim()))
                    .collect();
                clipboard.cut = false;
            }
        }
        if clipboard.paths.is_empty() {
            page.set_status("Clipboard is empty");
            return;
        }

        let paths = clipboard.paths;
        let cut = clipboard.cut;
        if cut {
            self.state.clipboard.borrow_mut().paths.clear();
        }
        let total_bytes: u64 = paths
            .iter()
            .filter(|source| source.parent() != Some(destination.as_path()))
            .map(|source| transfer_source_bytes(source))
            .sum();
        page.spawn_operation_with_progress(
            if cut { "Moving" } else { "Copying" },
            move |progress| {
                let mut done = 0u64;
                let mut copied = 0usize;
                for source in paths {
                    if source.parent() == Some(destination.as_path()) {
                        continue;
                    }
                    let name = source
                        .file_name()
                        .ok_or_else(|| format!("{} has no file name", source.display()))?;
                    let display = name.to_string_lossy().into_owned();
                    progress(done, Some(total_bytes), &display);
                    let candidate = destination.join(name);
                    if cut {
                        ops::move_path_with_progress(
                            &source,
                            &candidate,
                            ExistingTarget::Replace,
                            &mut |bytes| {
                                done += bytes;
                                progress(done, Some(total_bytes), &display);
                            },
                        )
                        .map_err(|error| error.to_string())?;
                    } else {
                        ops::copy_path_with_progress(
                            &source,
                            &candidate,
                            ExistingTarget::Replace,
                            &mut |bytes| {
                                done += bytes;
                                progress(done, Some(total_bytes), &display);
                            },
                        )
                        .map_err(|error| error.to_string())?;
                    }
                    copied += 1;
                }
                Ok(format!("{} item(s) pasted", copied))
            },
        );
    }

    fn delete_selection(&self, permanent: bool) {
        let Some((page, paths)) = self.selected_page() else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        let in_trash = page.in_trash();
        let confirm = self.state.config.borrow().confirm_delete;
        if confirm {
            let message = if permanent || in_trash {
                format!(
                    "Permanently delete {} item(s)? This cannot be undone.",
                    paths.len()
                )
            } else {
                format!("Move {} item(s) to Trash?", paths.len())
            };
            if !confirm_dialog(&self.window, &message) {
                return;
            }
        }
        let use_trash = self.state.config.borrow().use_trash && !permanent && !in_trash;
        page.spawn_operation(
            if use_trash {
                "Moving to Trash…"
            } else {
                "Deleting…"
            },
            move || {
                let context = TrashContext::default();
                let mut count = 0usize;
                if in_trash {
                    let entries = context.list().map_err(|error| error.to_string())?;
                    for path in paths {
                        let entry = entries
                            .iter()
                            .find(|entry| entry.trash_path == path)
                            .ok_or_else(|| format!("{} is not a Trash entry", path.display()))?;
                        context
                            .remove_permanently(entry)
                            .map_err(|error| error.to_string())?;
                        count += 1;
                    }
                } else {
                    for path in paths {
                        if use_trash {
                            context.trash(&path).map_err(|error| error.to_string())?;
                        } else {
                            ops::remove_path(&path).map_err(|error| error.to_string())?;
                        }
                        count += 1;
                    }
                }
                Ok(format!("{} item(s) deleted", count))
            },
        );
    }

    fn restore_selection(&self) {
        let Some((page, paths)) = self.selected_page() else {
            return;
        };
        if paths.is_empty() || !page.in_trash() {
            return;
        }
        page.spawn_operation("Restoring…", move || {
            let context = TrashContext::default();
            let entries = context.list().map_err(|error| error.to_string())?;
            let mut count = 0usize;
            for path in paths {
                let entry = entries
                    .iter()
                    .find(|entry| entry.trash_path == path)
                    .ok_or_else(|| format!("{} is not a Trash entry", path.display()))?;
                context.restore(entry).map_err(|error| error.to_string())?;
                count += 1;
            }
            Ok(format!("{count} item(s) restored"))
        });
    }

    fn rename_selection(&self) {
        let Some((page, paths)) = self.selected_page() else {
            return;
        };
        if paths.len() != 1 {
            page.set_status("Select one item to rename");
            return;
        }
        let source = paths.into_iter().next().unwrap();
        let Some(name) = ask_text(
            &self.window,
            "Rename",
            "New name:",
            &source.file_name().unwrap_or_default().to_string_lossy(),
        ) else {
            return;
        };
        if name.trim().is_empty() {
            return;
        }
        let destination = source.with_file_name(name.trim());
        if destination == source {
            return;
        }
        if destination.exists() {
            show_error(Some(&self.window), "A file with that name already exists.");
            return;
        }
        match ops::rename_path(&source, &destination) {
            Ok(()) => page.reload(),
            Err(error) => show_error(Some(&self.window), &format!("Rename failed: {error}")),
        }
    }

    fn new_folder(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        let Some(name) = ask_text(&self.window, "New Folder", "Folder name:", "New Folder") else {
            return;
        };
        if name.trim().is_empty() {
            return;
        }
        let path = page.path.borrow().join(name.trim());
        match fs::create_dir(&path) {
            Ok(()) => page.reload(),
            Err(error) => show_error(
                Some(&self.window),
                &format!("Cannot create folder: {error}"),
            ),
        }
    }

    fn new_file(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        let Some(name) = ask_text(&self.window, "New File", "File name:", "New File") else {
            return;
        };
        if name.trim().is_empty() {
            return;
        }
        let path = page.path.borrow().join(name.trim());
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => page.reload(),
            Err(error) => show_error(Some(&self.window), &format!("Cannot create file: {error}")),
        }
    }

    /// Spawn a terminal emulator in the active folder.
    fn open_in_terminal(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        let path = page.path.borrow().clone();

        let mut candidates: Vec<(OsString, Vec<OsString>)> = Vec::new();
        let configured = self.state.config.borrow().terminal_command.clone();
        if let Some(candidate) = terminal_command_candidate(&configured, &path) {
            candidates.push(candidate);
        }
        if let Some(terminal) = env::var_os("TERMINAL") {
            if !terminal.is_empty() {
                candidates.push((terminal, Vec::new()));
            }
        }
        let with_equals = |prefix: &str| {
            let mut arg = OsString::from(prefix);
            arg.push(&path);
            vec![arg]
        };
        let separate = |prefix: &str| vec![OsString::from(prefix), path.as_os_str().to_os_string()];
        // st-family starts its shell in $HOME; wrap with -e sh that cd's first.
        let st_like = |program: &'static str| {
            (
                OsString::from(program),
                vec![
                    OsString::from("-e"),
                    OsString::from("sh"),
                    OsString::from("-c"),
                    // Not exec: kill our parent st-rust afterwards; it
                    // stays open after its command exits (unlike st).
                    OsString::from(
                        "cd -- \"$1\"; \"${SHELL:-sh}\"; kill -TERM \"$PPID\" 2>/dev/null",
                    ),
                    OsString::from("sh"),
                    path.as_os_str().to_os_string(),
                ],
            )
        };
        candidates.extend([
            ("x-terminal-emulator".into(), Vec::new()),
            ("gnome-terminal".into(), with_equals("--working-directory=")),
            ("konsole".into(), separate("--workdir")),
            ("xfce4-terminal".into(), with_equals("--working-directory=")),
            ("mate-terminal".into(), with_equals("--working-directory=")),
            ("lxterminal".into(), with_equals("--working-directory=")),
            ("tilix".into(), with_equals("--working-directory=")),
            ("alacritty".into(), separate("--working-directory")),
            ("kitty".into(), separate("--directory")),
            ("foot".into(), with_equals("--working-directory=")),
            (
                "wezterm".into(),
                vec![
                    OsString::from("start"),
                    OsString::from("--cwd"),
                    path.as_os_str().to_os_string(),
                ],
            ),
            st_like("st-rust"),
            st_like("st"),
            ("urxvt".into(), Vec::new()),
            ("terminator".into(), Vec::new()),
            ("xterm".into(), Vec::new()),
        ]);

        for (program, args) in candidates {
            let mut command = std::process::Command::new(&program);
            command.args(&args).current_dir(&path);
            match spawn_reaping(&mut command) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    show_error(
                        Some(&self.window),
                        &format!("Cannot open terminal: {error}"),
                    );
                    return;
                }
            }
        }
        show_error(Some(&self.window), "No terminal emulator was found.");
    }

    fn open_selection(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        for path in page.selected_paths() {
            if path.is_dir() {
                page.navigate_to(path, true);
            } else {
                launch_path(Some(&self.window), &path);
            }
        }
    }

    fn open_selection_in_new_tab(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        for path in page.selected_paths() {
            if path.is_dir() {
                self.add_tab(path);
            } else {
                launch_path(Some(&self.window), &path);
            }
        }
    }

    fn open_selection_in_new_window(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        let paths = page.selected_paths();
        if !paths.is_empty() {
            self.state.open_paths(paths, true);
        }
    }

    fn empty_trash(&self) {
        if !confirm_dialog(&self.window, "Empty the Trash permanently?") {
            return;
        }
        match TrashContext::default().empty() {
            Ok(()) => {
                if let Some(page) = self.active_page() {
                    page.reload();
                    page.set_status("Trash emptied");
                }
                self.rebuild_sidebar();
            }
            Err(error) => show_error(Some(&self.window), &format!("Cannot empty Trash: {error}")),
        }
    }
}

/// Folder currently marked as the drag-and-drop target. The user's exact
/// selection is saved before the first hovered folder owns the selection,
/// then restored when the drag leaves or ends.
#[derive(Clone)]
struct DropHover {
    is_icon_view: bool,
    tree_path: TreePath,
    saved_selection: Vec<PathBuf>,
}

#[derive(Clone)]
struct BrowserPage {
    state: AppState,
    window: ApplicationWindow,
    root: GtkBox,
    stack: Stack,
    icon_view: IconView,
    icon_store: ListStore,
    list_view: TreeView,
    list_columns: Vec<TreeViewColumn>,
    list_store: ListStore,
    location: Entry,
    path: Rc<RefCell<PathBuf>>,
    history: Rc<RefCell<Vec<PathBuf>>>,
    history_index: Rc<Cell<usize>>,
    hidden: Rc<Cell<bool>>,
    sort: Rc<Cell<SortOptions>>,
    view_mode: Rc<Cell<ViewMode>>,
    view_mode_explicit: Rc<Cell<bool>>,
    auto_thumbnail: Rc<Cell<bool>>,
    zoom: Rc<Cell<i32>>,
    cancel: Rc<RefCell<Option<ScanCancellation>>>,
    generation: Rc<Cell<u64>>,
    entries: Rc<RefCell<Vec<FileEntry>>>,
    entry_index: Rc<RefCell<HashMap<PathBuf, usize>>>,
    populate_index: Rc<Cell<usize>>,
    drag_armed: Rc<Cell<bool>>,
    drag_payload: Rc<RefCell<Vec<PathBuf>>>,
    drag_hover: Rc<RefCell<Option<DropHover>>>,
    dir_monitor: Rc<RefCell<Option<gio::FileMonitor>>>,
    reload_pending: Rc<Cell<bool>>,
    monitor_batch: Rc<RefCell<Vec<PathBuf>>>,
    monitor_full: Rc<Cell<bool>>,
    search_mode: Rc<Cell<bool>>,
    search_pattern: Rc<RefCell<Option<String>>>,
    status_text: Rc<RefCell<String>>,
    status_extra: Rc<RefCell<Option<String>>>,
    is_active: Rc<Cell<bool>>,
    status: Label,
    disk_status: Label,
    transfer_bar: gtk::ProgressBar,
    transfer_card: GtkBox,
    transfer_title: Label,
    transfer_detail: Label,
    empty_box: GtkBox,
    empty_label: Label,
    tab_label: Label,
}

impl BrowserPage {
    #[allow(clippy::too_many_arguments)] // shared window widgets passed through
    fn new(
        state: AppState,
        window: ApplicationWindow,
        status: Label,
        disk_status: Label,
        transfer_bar: gtk::ProgressBar,
        transfer_card: GtkBox,
        transfer_title: Label,
        transfer_detail: Label,
        location: Entry,
        initial: PathBuf,
    ) -> Self {
        let config = state.config.borrow();
        let hidden = Rc::new(Cell::new(false));
        let sort = Rc::new(Cell::new(config.sort));
        let view_mode = Rc::new(Cell::new(config.view_mode));
        let view_mode_explicit = Rc::new(Cell::new(false));
        let auto_thumbnail = Rc::new(Cell::new(false));
        let zoom = Rc::new(Cell::new(
            config.icon_zoom.clamp(ICON_ZOOM_MIN, ICON_ZOOM_MAX),
        ));
        let path = Rc::new(RefCell::new(initial));
        let history = Rc::new(RefCell::new(Vec::new()));
        let history_index = Rc::new(Cell::new(0));
        let cancel = Rc::new(RefCell::new(None));
        let generation = Rc::new(Cell::new(0));
        let entries = Rc::new(RefCell::new(Vec::new()));
        let entry_index = Rc::new(RefCell::new(HashMap::new()));
        let populate_index = Rc::new(Cell::new(0));
        let drag_armed = Rc::new(Cell::new(false));
        let drag_payload = Rc::new(RefCell::new(Vec::new()));
        let drag_hover = Rc::new(RefCell::new(None));
        let dir_monitor = Rc::new(RefCell::new(None));
        let reload_pending = Rc::new(Cell::new(false));
        let monitor_batch = Rc::new(RefCell::new(Vec::new()));
        let monitor_full = Rc::new(Cell::new(false));
        let search_mode = Rc::new(Cell::new(false));
        let search_pattern = Rc::new(RefCell::new(None));
        let status_text = Rc::new(RefCell::new("Loading…".to_owned()));
        let status_extra = Rc::new(RefCell::new(None));
        let is_active = Rc::new(Cell::new(false));

        let icon_store = ListStore::new(&[
            gdk_pixbuf::Pixbuf::static_type(),
            glib::Type::STRING,
            glib::Type::STRING,
            glib::Type::STRING,
            glib::Type::STRING,
            glib::Type::STRING,
        ]);
        let icon_view = IconView::with_model(&icon_store);
        icon_view.set_text_column(ICON_NAME_COLUMN);
        icon_view.set_pixbuf_column(ICON_COLUMN);
        icon_view.set_selection_mode(SelectionMode::Multiple);
        icon_view.set_item_width(ICON_VIEW_ITEM_WIDTH);
        icon_view.set_item_padding(6);
        icon_view.set_spacing(8);
        icon_view.set_row_spacing(12);
        icon_view.set_column_spacing(16);
        gtk::prelude::WidgetExt::set_margin(&icon_view, 10);
        icon_view.set_activate_on_single_click(config.single_click);
        icon_view.style_context().add_class("icon-view");

        let list_store = ListStore::new(&[
            gdk_pixbuf::Pixbuf::static_type(),
            glib::Type::STRING,
            glib::Type::STRING,
            glib::Type::STRING,
            glib::Type::STRING,
            glib::Type::STRING,
        ]);
        let list_view = TreeView::with_model(&list_store);
        list_view.set_widget_name("pcmanfm-rs-list");
        list_view.set_headers_visible(true);
        list_view.set_enable_search(false);
        list_view.set_rubber_banding(true);
        list_view.selection().set_mode(SelectionMode::Multiple);
        list_view
            .selection()
            .set_select_function(Some(Box::new(|_, _, _, _| true)));
        add_column(&list_view, "Name", LIST_ICON_COLUMN, LIST_NAME_COLUMN, true);
        add_column(&list_view, "Size", -1, LIST_SIZE_COLUMN, false);
        add_column(&list_view, "Type", -1, LIST_TYPE_COLUMN, false);
        add_column(&list_view, "Modified", -1, LIST_MODIFIED_COLUMN, false);
        let list_columns = list_view.columns();
        // Keep Size/Type/Modified readable instead of ellipsizing at the
        // right edge when the window is narrow.
        for (column, width) in list_columns.iter().skip(1).zip([80, 90, 150]) {
            column.set_min_width(width);
        }

        let icon_scroll = ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        icon_scroll.set_policy(PolicyType::Automatic, PolicyType::Automatic);
        icon_scroll.set_shadow_type(ShadowType::In);
        icon_scroll.add(&icon_view);

        let list_scroll = ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        list_scroll.set_policy(PolicyType::Automatic, PolicyType::Automatic);
        list_scroll.set_shadow_type(ShadowType::In);
        list_scroll.add(&list_view);

        let stack = Stack::new();
        stack.add_named(&icon_scroll, "icons");
        stack.add_named(&list_scroll, "list");

        // Centered placeholder shown when the folder has no entries.
        let empty_icon = gtk::Image::from_pixbuf(Some(
            &load_theme_icon(&state.icon_theme, "folder-open-symbolic", 96)
                .unwrap_or_else(|| blank_pixbuf(96)),
        ));
        empty_icon.set_halign(Align::Center);
        empty_icon.style_context().add_class("dim-label");
        let empty_label = Label::new(Some("This folder is empty"));
        empty_label.set_halign(Align::Center);
        empty_label.style_context().add_class("dim-label");
        let empty_box = GtkBox::new(Orientation::Vertical, 10);
        empty_box.set_halign(Align::Center);
        empty_box.set_valign(Align::Center);
        empty_box.pack_start(&empty_icon, false, false, 0);
        empty_box.pack_start(&empty_label, false, false, 0);
        empty_box.set_visible(false);

        let overlay = gtk::Overlay::new();
        overlay.add(&stack);
        overlay.add_overlay(&empty_box);

        let root = GtkBox::new(Orientation::Vertical, 0);
        root.pack_start(&overlay, true, true, 0);

        let tab_label = Label::new(Some("Home"));
        tab_label.set_ellipsize(pango::EllipsizeMode::End);
        tab_label.set_max_width_chars(18);
        tab_label.set_width_chars(12);
        drop(config);

        let page = Self {
            state,
            window,
            root,
            stack,
            icon_view,
            icon_store,
            list_view,
            list_columns,
            list_store,
            location,
            path,
            history,
            history_index,
            hidden,
            sort,
            view_mode,
            view_mode_explicit,
            auto_thumbnail,
            zoom,
            cancel,
            generation,
            entries,
            entry_index,
            populate_index,
            drag_armed,
            drag_payload,
            drag_hover,
            dir_monitor,
            reload_pending,
            monitor_batch,
            monitor_full,
            search_mode,
            search_pattern,
            status_text,
            status_extra,
            is_active,
            status,
            disk_status,
            transfer_bar,
            transfer_card,
            transfer_title,
            transfer_detail,
            empty_box,
            empty_label,
            tab_label,
        };
        page.connect_signals();
        page.apply_view_mode();
        page
    }

    fn connect_signals(&self) {
        let this = self.clone();
        self.icon_view.connect_item_activated(move |_, path| {
            this.activate_path(path);
        });

        let this = self.clone();
        self.list_view.connect_row_activated(move |_, path, _| {
            this.activate_path(path);
        });

        let this = self.clone();
        self.icon_view.connect_selection_changed(move |_| {
            this.update_selection_status();
        });

        let this = self.clone();
        self.list_view.selection().connect_changed(move |_| {
            this.update_selection_status();
        });

        let this = self.clone();
        self.icon_view
            .connect_button_press_event(move |view, event| this.on_button_press(view, event));
        let this = self.clone();
        self.list_view
            .connect_button_press_event(move |view, event| this.on_button_press(view, event));

        self.setup_drag_and_drop();
    }

    fn setup_drag_and_drop(&self) {
        self.setup_drag_source(&self.icon_view);
        self.setup_drag_source(&self.list_view);
        self.setup_drop_target(&self.icon_view, true);
        self.setup_drop_target(&self.list_view, false);
    }

    fn setup_drag_source(&self, widget: &impl IsA<gtk::Widget>) {
        widget.drag_source_set(
            gdk::ModifierType::BUTTON1_MASK,
            &uri_targets(),
            gdk::DragAction::MOVE,
        );

        let this = self.clone();
        widget.connect_drag_data_get(move |_, _, data, info, _| {
            if info != DND_TARGET_INFO {
                return;
            }
            // Use the snapshot taken in drag-begin: hover highlighting changes
            // the live selection while the drag is in flight.
            let paths = this.drag_payload.borrow().clone();
            let uris: Vec<String> = paths
                .iter()
                .map(|path| bookmarks::path_to_uri(path))
                .collect();
            let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
            data.set_uris(&refs);
        });

        let state = self.state.clone();
        let this = self.clone();
        widget.connect_drag_begin(move |_, context| {
            if !this.drag_armed.get() {
                // The press did not land on an item, so carry no payload. Do
                // not call drag_cancel() here: on the X11 backend that can
                // leave the pointer grab active and the application looks
                // frozen until it is killed.
                *this.drag_payload.borrow_mut() = Vec::new();
                state.internal_drag.set(false);
                return;
            }
            state.internal_drag.set(true);
            // Moving entries out of Trash this way would bypass the .trashinfo
            // bookkeeping; require the explicit Restore action instead.
            *this.drag_payload.borrow_mut() = if this.in_trash() {
                Vec::new()
            } else {
                this.selected_paths()
            };
            let icon = this
                .drag_payload
                .borrow()
                .first()
                .map(|path| {
                    if path.is_dir() {
                        "folder"
                    } else {
                        "text-x-generic"
                    }
                })
                .unwrap_or("text-x-generic");
            if let Some(pixbuf) = load_theme_icon(&this.state.icon_theme, icon, 48) {
                context.drag_set_icon_pixbuf(&pixbuf, 16, 16);
            }
        });
        let state = self.state.clone();
        let this = self.clone();
        widget.connect_drag_end(move |_, _| {
            this.drag_armed.set(false);
            state.internal_drag.set(false);
            this.drag_payload.borrow_mut().clear();
            this.clear_drop_target();
        });
    }

    fn setup_drop_target(&self, widget: &impl IsA<gtk::Widget>, is_icon_view: bool) {
        // See setup_sidebar_drop: handle the drop ourselves so gtk_drag_finish
        // runs exactly once.
        widget.drag_dest_set(
            DestDefaults::MOTION | DestDefaults::HIGHLIGHT,
            &drop_targets(),
            gdk::DragAction::MOVE | gdk::DragAction::COPY,
        );

        let this = self.clone();
        widget.connect_drag_drop(move |widget, context, x, y, time| {
            match widget.drag_dest_find_target(context, None) {
                Some(target) if target.name() == DND_XDS_TARGET => {
                    // XDS direct save: advertise the destination path on
                    // the source window before requesting its data.
                    let dest_dir = this.drop_destination_at(is_icon_view, x, y);
                    if xds_prepare(&context.source_window(), &dest_dir) {
                        widget.drag_get_data(context, &target, time);
                    } else {
                        context.drag_finish(false, false, time);
                    }
                    true
                }
                Some(target) => {
                    widget.drag_get_data(context, &target, time);
                    true
                }
                None => {
                    context.drag_finish(false, false, time);
                    true
                }
            }
        });

        let state = self.state.clone();
        let this = self.clone();
        widget.connect_drag_motion(move |_, context, x, y, time| {
            let action = if state.internal_drag.get() {
                gdk::DragAction::MOVE
            } else {
                gdk::DragAction::COPY
            };
            context.drag_status(action, time);
            let tree_path = if is_icon_view {
                this.icon_view.path_at_pos(x, y)
            } else {
                this.list_view
                    .path_at_pos(x, y)
                    .and_then(|(tree_path, _, _, _)| tree_path)
            };
            let folder = tree_path.filter(|tree_path| {
                this.entry_at(tree_path)
                    .map(|entry| entry.is_directory)
                    .unwrap_or(false)
            });
            this.mark_drop_target(is_icon_view, folder);
            true
        });

        let this = self.clone();
        widget.connect_drag_leave(move |_, _, _| {
            this.clear_drop_target();
        });

        let this = self.clone();
        widget.connect_drag_data_received(move |_, context, x, y, data, info, time| {
            this.clear_drop_target();
            if info == DND_XDS_INFO {
                match data.data().first().copied() {
                    Some(b'S') => {
                        this.reload();
                        this.set_status("Saved by direct save");
                    }
                    Some(b'F') => {
                        xds_clear_target(&context.source_window());
                        this.set_status("Direct save fallback not supported");
                    }
                    _ => {}
                }
                context.drag_finish(true, false, time);
                return;
            }
            if info != DND_TARGET_INFO {
                context.drag_finish(false, false, time);
                return;
            }
            let paths: Vec<PathBuf> = data
                .uris()
                .iter()
                .filter_map(|uri| bookmarks::uri_to_path(uri.as_str()))
                .collect();
            if paths.is_empty() {
                context.drag_finish(false, false, time);
                return;
            }

            let destination = this.drop_destination_at(is_icon_view, x, y);
            let copy = !this.state.internal_drag.get();
            // Finish the drag before showing any conflict prompt so an
            // external drag source is not left waiting on our dialog.
            context.drag_finish(true, false, time);
            // Let the drag context release its pointer grab before running the
            // transfer. Running it inline can leave the grab active while a
            // modal conflict prompt is shown, which makes the whole app look
            // frozen.
            let this = this.clone();
            glib::idle_add_local_once(move || this.drop_paths(destination, paths, copy));
        });
    }

    fn main_window(&self) -> Option<MainWindow> {
        self.state
            .windows
            .borrow()
            .iter()
            .find(|candidate| candidate.window == self.window)
            .cloned()
    }

    /// Context menu for the folder itself, shown when the right-click does not
    /// land on an item.
    fn show_empty_space_menu(&self, event: &gdk::EventButton) {
        let in_trash = self.in_trash();
        let folder = self.path.borrow().clone();
        let menu = gtk::Menu::new();

        if !in_trash {
            let new_file = menu_item("New File…", "");
            let this = self.clone();
            new_file.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.new_file();
                }
            });
            menu.append(&new_file);

            let new_folder = menu_item("New Folder…", "Ctrl+Shift+N");
            let this = self.clone();
            new_folder.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.new_folder();
                }
            });
            menu.append(&new_folder);

            let terminal = menu_item("Open in Terminal", "");
            let this = self.clone();
            terminal.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.open_in_terminal();
                }
            });
            menu.append(&terminal);
            menu.append(&gtk::SeparatorMenuItem::new());
        }

        let select_all = menu_item("Select All", "Ctrl+A");
        let this = self.clone();
        select_all.connect_activate(move |_| this.select_all());
        menu.append(&select_all);

        let current_sort = self.sort.get();
        let sort_menu = gtk::Menu::new();
        let mut radio_group: Option<gtk::RadioMenuItem> = None;
        for (label, field) in [
            ("By Name", SortField::Name),
            ("By Type", SortField::Type),
            ("By Size", SortField::Size),
            ("By Modified", SortField::Modified),
        ] {
            let item = if let Some(first) = radio_group.as_ref() {
                let item = gtk::RadioMenuItem::from_widget(first);
                item.set_label(label);
                item
            } else {
                let first = gtk::RadioMenuItem::new();
                first.set_label(label);
                radio_group = Some(first.clone());
                first
            };
            item.set_active(current_sort.field == field);
            let this = self.clone();
            item.connect_toggled(move |item| {
                if item.is_active() {
                    let mut sort = this.sort.get();
                    sort.field = field;
                    this.set_sort(sort);
                }
            });
            sort_menu.append(&item);
        }
        sort_menu.append(&gtk::SeparatorMenuItem::new());
        let ascending = gtk::CheckMenuItem::with_label("Ascending");
        ascending.set_active(current_sort.ascending);
        let this = self.clone();
        ascending.connect_activate(move |item| {
            let mut sort = this.sort.get();
            sort.ascending = item.is_active();
            this.set_sort(sort);
        });
        sort_menu.append(&ascending);
        let sort_item = gtk::MenuItem::with_label("Sort By");
        sort_item.set_submenu(Some(&sort_menu));
        menu.append(&sort_item);

        let hidden = gtk::CheckMenuItem::with_label("Show Hidden Files");
        hidden.set_active(self.hidden.get());
        let this = self.clone();
        hidden.connect_activate(move |item| this.set_hidden(item.is_active()));
        menu.append(&hidden);
        menu.append(&gtk::SeparatorMenuItem::new());

        if !in_trash {
            let paste = menu_item("Paste", "Ctrl+V");
            let this = self.clone();
            let destination = folder.clone();
            paste.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.paste_into(this.clone(), destination.clone());
                }
            });
            menu.append(&paste);
        }

        let properties = menu_item("Properties", "");
        let this = self.clone();
        let properties_folder = folder.clone();
        properties.connect_activate(move |_| {
            show_properties(&this.window, &properties_folder);
        });
        if !in_trash {
            menu.append(&copy_path_submenu(self.clone(), Some(folder.clone())));
        }
        menu.append(&properties);

        menu.show_all();
        menu.popup_easy(event.button(), event.time());
    }

    fn on_button_press(
        &self,
        widget: &impl IsA<gtk::Widget>,
        event: &gdk::EventButton,
    ) -> glib::Propagation {
        if event.button() != 3 {
            if event.button() == 1 {
                let (x, y) = event.position();
                let on_item = if self.stack.visible_child_name().as_deref() == Some("list") {
                    self.list_view
                        .path_at_pos(x as i32, y as i32)
                        .and_then(|(tree_path, _, _, _)| tree_path)
                        .is_some()
                } else {
                    self.icon_view.path_at_pos(x as i32, y as i32).is_some()
                };
                // Only arm drag-and-drop when the press lands on an item;
                // otherwise the drag source would swallow rubber-band selection.
                self.drag_armed.set(on_item);
            }
            return glib::Propagation::Proceed;
        }
        // Mark the item under the pointer before building the menu, so every
        // context action targets the clicked folder or file.
        let in_list = self.stack.visible_child_name().as_deref() == Some("list");
        let (x, y) = event.position();
        let tree_path = if in_list {
            self.list_view
                .path_at_pos(x as i32, y as i32)
                .and_then(|(tree_path, _, _, _)| tree_path)
        } else {
            self.icon_view.path_at_pos(x as i32, y as i32)
        };
        let Some(tree_path) = tree_path else {
            // Right-clicking empty space acts on the open folder rather than
            // on a selected item.
            self.show_empty_space_menu(event);
            return glib::Propagation::Stop;
        };
        self.mark_for_context_menu(&tree_path);
        let context_entry = self.entry_at(&tree_path);
        let in_trash = self.in_trash();
        // Paste into the clicked directory, or into the open folder when the
        // menu was opened over a file.
        let paste_destination = context_entry
            .as_ref()
            .filter(|entry| entry.is_directory)
            .map(|entry| entry.path.clone())
            .unwrap_or_else(|| self.path.borrow().clone());

        let menu = gtk::Menu::new();
        let open = menu_item("Open", "Return");
        let this = self.clone();
        open.connect_activate(move |_| {
            if let Some(main) = this.main_window() {
                main.open_selection();
            }
        });
        menu.append(&open);

        let open_tab = menu_item("Open in New Tab", "");
        let this = self.clone();
        open_tab.connect_activate(move |_| {
            if let Some(main) = this.main_window() {
                main.open_selection_in_new_tab();
            }
        });
        menu.append(&open_tab);

        let open_window = menu_item("Open in New Window", "");
        let this = self.clone();
        open_window.connect_activate(move |_| {
            if let Some(main) = this.main_window() {
                main.open_selection_in_new_window();
            }
        });
        menu.append(&open_window);

        if let Some(entry) = &context_entry {
            if !entry.is_directory {
                menu.append(&open_with_menu_item(
                    &self.window,
                    &entry.path,
                    &self.state.config.borrow().terminal_command.clone(),
                ));
            }
        }
        menu.append(&gtk::SeparatorMenuItem::new());

        let cut = menu_item("Cut", "Ctrl+X");
        let this = self.clone();
        cut.connect_activate(move |_| {
            if let Some(main) = this.main_window() {
                main.cut_selection();
            }
        });
        menu.append(&cut);

        let copy = menu_item("Copy", "Ctrl+C");
        let this = self.clone();
        copy.connect_activate(move |_| {
            if let Some(main) = this.main_window() {
                main.copy_selection();
            }
        });
        menu.append(&copy);
        menu.append(&copy_path_submenu(self.clone(), None));

        if !in_trash {
            let paste = menu_item("Paste", "Ctrl+V");
            let this = self.clone();
            paste.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.paste_into(this.clone(), paste_destination.clone());
                }
            });
            menu.append(&paste);
        }

        let rename = menu_item("Rename…", "F2");
        let this = self.clone();
        rename.connect_activate(move |_| {
            if let Some(main) = this.main_window() {
                main.rename_selection();
            }
        });
        menu.append(&rename);
        menu.append(&gtk::SeparatorMenuItem::new());

        if in_trash {
            let restore = menu_item("Restore from Trash", "");
            let this = self.clone();
            restore.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.restore_selection();
                }
            });
            menu.append(&restore);

            let delete = menu_item("Delete Permanently", "Delete");
            let this = self.clone();
            delete.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.delete_selection(true);
                }
            });
            menu.append(&delete);

            let empty_trash = menu_item("Empty Trash", "");
            let this = self.clone();
            empty_trash.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.empty_trash();
                }
            });
            menu.append(&empty_trash);
        } else {
            let trash_item = menu_item("Move to Trash", "Delete");
            let this = self.clone();
            trash_item.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.delete_selection(false);
                }
            });
            menu.append(&trash_item);

            let delete = menu_item("Delete Permanently…", "Shift+Delete");
            let this = self.clone();
            delete.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.delete_selection(true);
                }
            });
            menu.append(&delete);
        }

        let selected = self.selected_paths();
        if !selected.is_empty() && !in_trash {
            menu.append(&gtk::SeparatorMenuItem::new());
            let compress = gtk::MenuItem::with_label("Compress");
            let compress_menu = gtk::Menu::new();
            for (label, format) in [
                ("ZIP archive (.zip)", ArchiveFormat::Zip),
                ("7z archive (.7z)", ArchiveFormat::SevenZ),
                ("Tar + gzip (.tar.gz)", ArchiveFormat::TarGz),
                ("Tar (.tar)", ArchiveFormat::Tar),
            ] {
                let item = gtk::MenuItem::with_label(label);
                let this = self.clone();
                item.connect_activate(move |_| this.compress_selection(format));
                compress_menu.append(&item);
            }
            compress.set_submenu(Some(&compress_menu));
            menu.append(&compress);

            if let [single] = selected.as_slice() {
                if archive::looks_like_archive(single) && single.is_file() {
                    let extract_here = gtk::MenuItem::with_label("Extract Here");
                    let this = self.clone();
                    extract_here.connect_activate(move |_| this.extract_selection(false));
                    menu.append(&extract_here);
                    let extract_to = gtk::MenuItem::with_label("Extract To…");
                    let this = self.clone();
                    extract_to.connect_activate(move |_| this.extract_selection(true));
                    menu.append(&extract_to);
                }
            }
        }

        menu.append(&gtk::SeparatorMenuItem::new());
        let properties = menu_item("Properties", "");
        let this = self.clone();
        properties.connect_activate(move |_| {
            let paths = this.selected_paths();
            if let Some(path) = paths.first() {
                show_properties(&this.window, path);
            }
        });
        menu.append(&properties);
        menu.show_all();
        let _ = widget;
        menu.popup_easy(event.button(), event.time());
        glib::Propagation::Stop
    }

    fn activate_path(&self, tree_path: &TreePath) {
        let Some(entry) = self.entry_at(tree_path) else {
            return;
        };
        if entry.is_directory {
            self.navigate_to(entry.path.clone(), true);
        } else {
            launch_path(Some(&self.window), &entry.path);
        }
    }

    fn entry_at(&self, tree_path: &TreePath) -> Option<FileEntry> {
        let index = tree_path.indices().first().copied()? as usize;
        self.entries.borrow().get(index).cloned()
    }

    /// Folder a drop at (`x`, `y`) lands in: the folder under the pointer,
    /// or the open folder when dropped over a file / empty space.
    fn drop_destination_at(&self, is_icon_view: bool, x: i32, y: i32) -> PathBuf {
        let target = if is_icon_view {
            self.icon_view
                .path_at_pos(x, y)
                .and_then(|tree_path| self.entry_at(&tree_path))
        } else {
            self.list_view
                .path_at_pos(x, y)
                .and_then(|(tree_path, _, _, _)| tree_path)
                .and_then(|tree_path| self.entry_at(&tree_path))
        };
        target
            .filter(|entry| entry.is_directory)
            .map(|entry| entry.path)
            .unwrap_or_else(|| self.path.borrow().clone())
    }

    fn in_trash(&self) -> bool {
        self.path.borrow().as_path() == TrashContext::default().files_dir()
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if self.stack.visible_child_name().as_deref() == Some("list") {
            let (rows, model) = self.list_view.selection().selected_rows();
            for path in rows {
                if let Some(iter) = model.iter(&path) {
                    if let Ok(value) = model.value(&iter, LIST_PATH_COLUMN).get::<String>() {
                        if let Some(path) = bookmarks::uri_to_path(&value) {
                            paths.push(path);
                        }
                    }
                }
            }
        } else {
            for tree_path in self.icon_view.selected_items() {
                if let Some(iter) = self.icon_store.iter(&tree_path) {
                    if let Ok(value) = self
                        .icon_store
                        .value(&iter, ICON_PATH_COLUMN)
                        .get::<String>()
                    {
                        if let Some(path) = bookmarks::uri_to_path(&value) {
                            paths.push(path);
                        }
                    }
                }
            }
        }
        paths
    }

    /// Put paths on the system clipboard as plain text (or URIs) for pasting
    /// into a terminal/editor. Unlike Copy, this does not touch the internal
    /// file clipboard used for paste operations.
    fn copy_paths_to_clipboard(&self, paths: &[PathBuf], as_uri: bool) {
        if paths.is_empty() {
            return;
        }
        set_clipboard_text(&copy_path_text(paths, as_uri));
        let count = paths.len();
        let noun = if as_uri {
            if count == 1 {
                "URI"
            } else {
                "URIs"
            }
        } else if count == 1 {
            "path"
        } else {
            "paths"
        };
        self.set_status(&format!("Copied {count} {noun} to clipboard"));
    }

    /// Select the item under a right-click so the context menu always acts on
    /// the folder or file the user pointed at. Right-clicking inside an
    /// existing multi-selection leaves that selection intact.
    fn mark_for_context_menu(&self, tree_path: &TreePath) {
        let in_list = self.stack.visible_child_name().as_deref() == Some("list");
        let already_selected = if in_list {
            self.list_view.selection().path_is_selected(tree_path)
        } else {
            self.icon_view.path_is_selected(tree_path)
        };
        if already_selected {
            return;
        }
        if in_list {
            self.list_view.selection().unselect_all();
            self.list_view.selection().select_path(tree_path);
        } else {
            self.icon_view.unselect_all();
            self.icon_view.select_path(tree_path);
        }
    }

    /// Highlight the folder under a drag cursor. Selection is used as the
    /// marker because it is visible in both icon and list views; the original
    /// drag payload is snapshotted separately so this cannot alter the drag.
    fn mark_drop_target(&self, is_icon_view: bool, tree_path: Option<TreePath>) {
        let saved_selection = {
            let current = self.drag_hover.borrow();
            let same = match (tree_path.as_ref(), current.as_ref()) {
                (None, None) => true,
                (Some(path), Some(hover)) => {
                    hover.is_icon_view == is_icon_view && &hover.tree_path == path
                }
                _ => false,
            };
            if same {
                return;
            }
            current.as_ref().map(|hover| hover.saved_selection.clone())
        };

        if let Some(previous) = self.drag_hover.borrow_mut().take() {
            self.remove_drop_mark(&previous);
        }
        let Some(tree_path) = tree_path else {
            return;
        };
        let saved_selection = saved_selection.unwrap_or_else(|| self.selected_paths());
        if is_icon_view {
            self.icon_view.unselect_all();
            self.icon_view.select_path(&tree_path);
        } else {
            self.list_view.selection().unselect_all();
            self.list_view.selection().select_path(&tree_path);
        }
        if self.is_active.get() {
            if let Some(entry) = self.entry_at(&tree_path) {
                self.set_status(&format!("Drop into {}…", entry.name.to_string_lossy()));
            }
        }
        *self.drag_hover.borrow_mut() = Some(DropHover {
            is_icon_view,
            tree_path,
            saved_selection,
        });
    }

    fn remove_drop_mark(&self, hover: &DropHover) {
        if hover.is_icon_view {
            self.icon_view.unselect_all();
        } else {
            self.list_view.selection().unselect_all();
        }
        for path in &hover.saved_selection {
            if let Some(index) = self.entry_index.borrow().get(path).copied() {
                let Some(iter) = row_iter(
                    if hover.is_icon_view {
                        &self.icon_store
                    } else {
                        &self.list_store
                    },
                    index,
                ) else {
                    continue;
                };
                if hover.is_icon_view {
                    if let Some(tree_path) = self.icon_store.path(&iter) {
                        self.icon_view.select_path(&tree_path);
                    }
                } else if let Some(tree_path) = self.list_store.path(&iter) {
                    self.list_view.selection().select_path(&tree_path);
                }
            }
        }
    }

    fn clear_drop_target(&self) {
        if let Some(previous) = self.drag_hover.borrow_mut().take() {
            self.remove_drop_mark(&previous);
        }
        if self.is_active.get() {
            self.update_status();
        }
    }

    fn select_all(&self) {
        if self.stack.visible_child_name().as_deref() == Some("list") {
            self.list_view.selection().select_all();
        } else {
            self.icon_view.select_all();
        }
    }

    fn navigate_to(&self, target: PathBuf, record_history: bool) {
        let target = resolve_path_for(&self.path.borrow(), &target);
        let metadata = match fs::metadata(&target) {
            Ok(metadata) => metadata,
            Err(error) => {
                show_error(
                    Some(&self.window),
                    &format!("Cannot open {}: {error}", target.display()),
                );
                return;
            }
        };
        if !metadata.is_dir() {
            launch_path(Some(&self.window), &target);
            return;
        }

        self.cancel_scan();
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        *self.path.borrow_mut() = target.clone();
        self.apply_folder_view_mode(&target);
        self.search_mode.set(false);
        self.search_pattern.borrow_mut().take();
        *self.status_extra.borrow_mut() = None;
        if self.is_active.get() {
            self.sync_location();
            self.update_disk_space();
            if let Some(main) = self.main_window() {
                main.sync_sidebar_selection();
            }
        }

        if record_history {
            let mut history = self.history.borrow_mut();
            let index = self.history_index.get();
            if index + 1 < history.len() {
                history.truncate(index + 1);
            }
            if history.last() != Some(&target) {
                history.push(target.clone());
                self.history_index.set(history.len().saturating_sub(1));
            }
        }
        self.update_title();
        self.load_directory(target, generation);
    }

    fn load_directory(&self, directory: PathBuf, generation: u64) {
        self.clear_models();
        self.set_status("Loading…");
        self.watch_directory(&directory);
        let token = ScanCancellation::default();
        *self.cancel.borrow_mut() = Some(token.clone());
        let hidden = if self.hidden.get() {
            let mut filter = HiddenFilter::default();
            filter.set(true);
            filter
        } else {
            HiddenFilter::default()
        };
        let sort = self.sort.get();
        let page = self.clone();
        let directory_for_error = directory.clone();
        let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
        receiver.attach(None, move |result: Result<DirectoryScan, ScanError>| {
            if page.generation.get() != generation || token2_cancelled(&page) {
                return glib::ControlFlow::Break;
            }
            match result {
                Ok(scan) => {
                    let count = scan.entries.len();
                    page.apply_entries(scan.entries, None);
                    if count == 0 {
                        page.set_status("Empty folder");
                    }
                }
                Err(ScanError::Cancelled) => {}
                Err(ScanError::Io(error)) => {
                    page.set_status(&format!("Cannot read folder: {error}"));
                    show_error(
                        Some(&page.window),
                        &format!("Cannot read {}: {error}", directory_for_error.display()),
                    );
                }
            }
            glib::ControlFlow::Break
        });
        thread::spawn(move || {
            let result = scan_directory(&directory, hidden, sort, &token);
            let _ = sender.send(result);
        });
    }

    fn start_search(&self, pattern: String) {
        let pattern = pattern.trim().to_owned();
        if pattern.is_empty() {
            self.reload();
            return;
        }
        self.cancel_scan();
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        self.search_mode.set(true);
        // Don't live-watch while showing aggregated search results.
        self.stop_directory_watch();
        *self.search_pattern.borrow_mut() = Some(pattern.clone());
        self.clear_models();
        self.set_status(&format!("Searching for “{pattern}”…"));
        self.update_title();

        let root = self.path.borrow().clone();
        let token = ScanCancellation::default();
        *self.cancel.borrow_mut() = Some(token.clone());
        let options = SearchOptions {
            pattern,
            case_sensitive: false,
            show_hidden: self.hidden.get(),
            max_depth: 64,
            max_results: 20_000,
            sort: self.sort.get(),
        };
        let page = self.clone();
        let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
        receiver.attach(
            None,
            move |result: Result<search::SearchOutcome, search::SearchError>| {
                if page.generation.get() != generation || token2_cancelled(&page) {
                    return glib::ControlFlow::Break;
                }
                match result {
                    Ok(outcome) => {
                        let mut extra = format!(
                            "Search results: {} item(s){}",
                            outcome.entries.len(),
                            if outcome.truncated {
                                " (limit reached)"
                            } else {
                                ""
                            }
                        );
                        if outcome.skipped_errors > 0 {
                            extra.push_str(&format!(" — {} unreadable", outcome.skipped_errors));
                        }
                        page.apply_entries(outcome.entries, Some(extra));
                    }
                    Err(search::SearchError::Cancelled) => {}
                    Err(search::SearchError::InvalidPattern) => {
                        page.set_status("Invalid search pattern")
                    }
                    Err(search::SearchError::Io(error)) => {
                        page.set_status(&format!("Search failed: {error}"))
                    }
                }
                glib::ControlFlow::Break
            },
        );
        thread::spawn(move || {
            let result = search::search(&root, &options, &token);
            let _ = sender.send(result);
        });
    }

    fn apply_entries(&self, entries: Vec<FileEntry>, extra: Option<String>) {
        self.clear_models();
        *self.entries.borrow_mut() = entries;
        {
            let entries = self.entries.borrow();
            let mut index = self.entry_index.borrow_mut();
            index.clear();
            index.reserve(entries.len());
            for (position, entry) in entries.iter().enumerate() {
                index.insert(entry.path.clone(), position);
            }
        }
        self.populate_index.set(0);
        *self.status_extra.borrow_mut() = extra;
        self.sync_empty_state();
        let page = self.clone();
        let generation = self.generation.get();
        if page.entries.borrow().is_empty() {
            page.update_status();
            return;
        }
        glib::idle_add_local(move || {
            if page.generation.get() != generation {
                return glib::ControlFlow::Break;
            }
            let start = page.populate_index.get();
            let total = page.entries.borrow().len();
            let batch = if page.view_mode.get() == ViewMode::Thumbnail {
                24
            } else {
                BATCH_SIZE
            };
            let end = (start + batch).min(total);
            let entries = page.entries.borrow();
            for entry in entries.iter().take(end).skip(start) {
                page.append_row(entry);
            }
            drop(entries);
            page.populate_index.set(end);
            if end >= total {
                page.update_status();
                glib::ControlFlow::Break
            } else {
                page.set_status(&format!("Loading… {end}/{total}"));
                glib::ControlFlow::Continue
            }
        });
    }

    /// Display values for one entry's rows in both stores.
    fn row_values(
        &self,
        entry: &FileEntry,
    ) -> (
        gdk_pixbuf::Pixbuf,
        gdk_pixbuf::Pixbuf,
        String,
        String,
        String,
        String,
        String,
    ) {
        let icon = load_icon(
            &self.state,
            entry,
            self.view_mode.get() == ViewMode::Thumbnail,
            self.icon_px(),
            self.thumbnail_px(),
        );
        let list_icon = load_list_icon(&self.state, entry, self.list_icon_px());
        let name = entry.name.to_string_lossy().into_owned();
        let uri = bookmarks::path_to_uri(&entry.path);
        let size = if entry.is_directory {
            String::from("—")
        } else {
            format_size(entry.size)
        };
        let kind = type_description(entry);
        let modified = entry
            .modified
            .map(format_time)
            .unwrap_or_else(|| String::from("—"));
        (icon, list_icon, name, uri, size, kind, modified)
    }

    fn append_row(&self, entry: &FileEntry) {
        let index = self.icon_store.iter_n_children(None).max(0) as usize;
        self.insert_row(entry, index);
    }

    /// Insert `entry`'s rows at `index` in both stores (append when at end).
    fn insert_row(&self, entry: &FileEntry, index: usize) {
        let (icon, list_icon, name, uri, size, kind, modified) = self.row_values(entry);
        let icon_pos =
            (index < self.icon_store.iter_n_children(None).max(0) as usize).then_some(index as u32);
        self.icon_store.insert_with_values(
            icon_pos,
            &[
                (ICON_COLUMN as u32, &icon),
                (ICON_NAME_COLUMN as u32, &name),
                (ICON_PATH_COLUMN as u32, &uri),
                (ICON_SIZE_COLUMN as u32, &size),
                (ICON_TYPE_COLUMN as u32, &kind),
                (ICON_MODIFIED_COLUMN as u32, &modified),
            ],
        );
        let list_pos =
            (index < self.list_store.iter_n_children(None).max(0) as usize).then_some(index as u32);
        self.list_store.insert_with_values(
            list_pos,
            &[
                (LIST_ICON_COLUMN as u32, &list_icon),
                (LIST_NAME_COLUMN as u32, &name),
                (LIST_SIZE_COLUMN as u32, &size),
                (LIST_TYPE_COLUMN as u32, &kind),
                (LIST_MODIFIED_COLUMN as u32, &modified),
                (LIST_PATH_COLUMN as u32, &uri),
            ],
        );
    }

    /// Refresh an existing entry's row values in place (same position).
    fn update_row(&self, entry: &FileEntry, index: usize) {
        let (icon, list_icon, name, uri, size, kind, modified) = self.row_values(entry);
        if let Some(iter) = row_iter(&self.icon_store, index) {
            self.icon_store
                .set_value(&iter, ICON_COLUMN as u32, &icon.to_value());
            self.icon_store
                .set_value(&iter, ICON_NAME_COLUMN as u32, &name.to_value());
            self.icon_store
                .set_value(&iter, ICON_PATH_COLUMN as u32, &uri.to_value());
            self.icon_store
                .set_value(&iter, ICON_SIZE_COLUMN as u32, &size.to_value());
            self.icon_store
                .set_value(&iter, ICON_TYPE_COLUMN as u32, &kind.to_value());
            self.icon_store
                .set_value(&iter, ICON_MODIFIED_COLUMN as u32, &modified.to_value());
        }
        if let Some(iter) = row_iter(&self.list_store, index) {
            self.list_store
                .set_value(&iter, LIST_ICON_COLUMN as u32, &list_icon.to_value());
            self.list_store
                .set_value(&iter, LIST_NAME_COLUMN as u32, &name.to_value());
            self.list_store
                .set_value(&iter, LIST_SIZE_COLUMN as u32, &size.to_value());
            self.list_store
                .set_value(&iter, LIST_TYPE_COLUMN as u32, &kind.to_value());
            self.list_store
                .set_value(&iter, LIST_MODIFIED_COLUMN as u32, &modified.to_value());
            self.list_store
                .set_value(&iter, LIST_PATH_COLUMN as u32, &uri.to_value());
        }
    }

    fn clear_models(&self) {
        self.icon_store.clear();
        self.list_store.clear();
        self.entries.borrow_mut().clear();
        self.entry_index.borrow_mut().clear();
        self.populate_index.set(0);
    }

    fn cancel_scan(&self) {
        if let Some(token) = self.cancel.borrow_mut().take() {
            token.cancel();
        }
    }

    fn reload(&self) {
        if self.search_mode.get() {
            if let Some(pattern) = self.search_pattern.borrow().clone() {
                self.start_search(pattern);
            }
        } else {
            let path = self.path.borrow().clone();
            let generation = self.generation.get().wrapping_add(1);
            self.generation.set(generation);
            self.load_directory(path, generation);
        }
    }

    fn go_back(&self) {
        let index = self.history_index.get();
        if index == 0 {
            return;
        }
        let target = self.history.borrow().get(index - 1).cloned();
        if let Some(target) = target {
            self.history_index.set(index - 1);
            self.navigate_to(target, false);
        }
    }

    fn go_forward(&self) {
        let index = self.history_index.get();
        let target = self.history.borrow().get(index + 1).cloned();
        if let Some(target) = target {
            self.history_index.set(index + 1);
            self.navigate_to(target, false);
        }
    }

    fn go_up(&self) {
        let parent = self.path.borrow().parent().map(Path::to_path_buf);
        if let Some(parent) = parent {
            self.navigate_to(parent, true);
        }
    }

    fn set_hidden(&self, enabled: bool) {
        if self.hidden.get() == enabled {
            return;
        }
        self.hidden.set(enabled);
        self.reload();
    }

    fn set_sort(&self, sort: SortOptions) {
        self.sort.set(sort);
        {
            let mut config = self.state.config.borrow_mut();
            config.sort = sort;
        }
        self.state.save_config();
        self.reload();
    }

    fn set_view_mode(&self, mode: ViewMode) {
        self.view_mode_explicit.set(true);
        self.auto_thumbnail.set(false);
        let previous = self.view_mode.get();
        if previous == mode {
            return;
        }
        self.view_mode.set(mode);
        self.state.config.borrow_mut().view_mode = mode;
        self.state.save_config();
        self.apply_view_mode();
        if previous == ViewMode::Thumbnail
            || mode == ViewMode::Thumbnail
            || (matches!(previous, ViewMode::Compact | ViewMode::Detailed)
                && matches!(mode, ViewMode::Compact | ViewMode::Detailed))
        {
            self.reload();
        }
    }

    /// Picture-heavy folders use thumbnails automatically until the user
    /// explicitly picks a view mode for the page.
    fn apply_folder_view_mode(&self, target: &Path) {
        if self.view_mode_explicit.get() {
            return;
        }
        if folder_prefers_thumbnails(target) {
            if self.view_mode.get() != ViewMode::Thumbnail {
                self.view_mode.set(ViewMode::Thumbnail);
                self.apply_view_mode();
            }
            self.auto_thumbnail.set(true);
        } else if self.auto_thumbnail.get() {
            let default_mode = self.state.config.borrow().view_mode;
            if self.view_mode.get() != default_mode {
                self.view_mode.set(default_mode);
                self.apply_view_mode();
            }
            self.auto_thumbnail.set(false);
        }
    }

    fn icon_px(&self) -> i32 {
        let base = if self.view_mode.get() == ViewMode::Thumbnail {
            THUMB_VIEW_ICON_PX
        } else {
            ICON_VIEW_PX
        };
        (base + self.zoom.get() * ICON_ZOOM_STEP).clamp(24, 240)
    }

    fn thumbnail_px(&self) -> i32 {
        (THUMB_VIEW_IMAGE_PX + self.zoom.get() * ICON_ZOOM_STEP * 2).clamp(64, 480)
    }

    fn list_icon_px(&self) -> i32 {
        if self.view_mode.get() == ViewMode::Compact {
            (14 + self.zoom.get() * 2).clamp(12, 32)
        } else {
            (LIST_ICON_PX + self.zoom.get() * 4).clamp(12, 48)
        }
    }

    fn item_width(&self) -> i32 {
        if self.view_mode.get() == ViewMode::Thumbnail {
            // GtkIconView doubles the text wrap width when a pixbuf renderer
            // is present.  Half the thumbnail width plus the cell padding
            // keeps labels wrapping inside the cell instead of widening the
            // column and collapsing the grid to a single column.
            (self.thumbnail_px() / 2 + 24).clamp(56, 480)
        } else {
            let padding = ICON_VIEW_ITEM_WIDTH - ICON_VIEW_PX;
            (self.icon_px() + padding).clamp(64, 320)
        }
    }

    fn set_zoom(&self, zoom: i32) {
        let zoom = zoom.clamp(ICON_ZOOM_MIN, ICON_ZOOM_MAX);
        if self.zoom.get() == zoom {
            return;
        }
        self.zoom.set(zoom);
        self.state.config.borrow_mut().icon_zoom = zoom;
        self.state.save_config();
        self.apply_view_mode();
        let entries = self.entries.borrow().clone();
        let extra = self.status_extra.borrow().clone();
        self.apply_entries(entries, extra);
    }

    fn apply_view_mode(&self) {
        let mode = self.view_mode.get();
        if mode == ViewMode::Icon || mode == ViewMode::Thumbnail {
            self.stack.set_visible_child_name("icons");
            self.icon_view.set_item_width(self.item_width());
        } else {
            self.stack.set_visible_child_name("list");
            // Compact vs Detailed share the list widget but differ in
            // density: Compact hides headers and the Type/Modified
            // columns (Name + Size only, smaller icons via list_icon_px);
            // Detailed shows headers and every column.
            let compact = mode == ViewMode::Compact;
            self.list_view.set_headers_visible(!compact);
            for (index, column) in self.list_columns.iter().enumerate() {
                column.set_visible(!compact || index < 2);
            }
        }
        self.apply_config_visibility();
        self.update_selection_status();
    }

    fn apply_config_visibility(&self) {
        let config = self.state.config.borrow();
        let single_click = config.single_click;
        drop(config);
        self.icon_view.set_activate_on_single_click(single_click);
        self.list_view.set_activate_on_single_click(single_click);
    }

    fn sync_location(&self) {
        self.location
            .set_text(&self.path.borrow().to_string_lossy());
        self.location.set_position(-1);
    }

    fn update_title(&self) {
        let label = if self.search_mode.get() {
            format!(
                "Search: {}",
                self.search_pattern.borrow().as_deref().unwrap_or("")
            )
        } else {
            let path = self.path.borrow();
            if path.as_path() == Path::new("/") {
                "File System".to_owned()
            } else {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned())
            }
        };
        self.tab_label.set_text(&label);
        self.tab_label
            .set_tooltip_text(Some(&self.path.borrow().to_string_lossy()));
        if self.is_active.get() {
            self.window.set_title(&format!("{label} — PCManFM Rs"));
        }
    }

    fn set_status(&self, text: &str) {
        *self.status_text.borrow_mut() = text.to_owned();
        if self.is_active.get() {
            self.status.set_text(text);
        }
    }

    /// Show transfer progress (text + determinate bar, or pulsing when
    /// `fraction` is None) in the shared status bar.
    fn show_transfer(&self, title: &str, detail: &str, fraction: Option<f64>) {
        if self.is_active.get() {
            self.transfer_card.set_visible(true);
            self.transfer_title
                .set_markup(&format!("<b>{}</b>", glib::markup_escape_text(title)));
            self.transfer_detail.set_text(detail);
            match fraction {
                Some(fraction) => self.transfer_bar.set_fraction(fraction.clamp(0.0, 1.0)),
                None => self.transfer_bar.pulse(),
            }
        }
    }

    fn hide_transfer(&self) {
        self.transfer_card.set_visible(false);
        self.transfer_bar.set_fraction(0.0);
    }

    fn show_status(&self) {
        self.update_status();
    }

    /// Show the centered placeholder when the view has no entries.
    fn sync_empty_state(&self) {
        let text = if self.search_mode.get() {
            "No matches found"
        } else if self.in_trash() {
            "Trash is empty"
        } else {
            "This folder is empty"
        };
        self.empty_label.set_text(text);
        self.empty_box.set_visible(self.entries.borrow().is_empty());
    }

    fn update_status(&self) {
        let count = self.entries.borrow().len();
        let base = if let Some(extra) = self.status_extra.borrow().as_ref() {
            format!("{extra} — {count} item(s)")
        } else {
            format!("{count} item(s)")
        };
        let selected = self.selected_paths();
        let text = if selected.is_empty() {
            base
        } else {
            let entries = self.entries.borrow();
            let index = self.entry_index.borrow();
            let mut total = 0u64;
            let mut selected_count = 0usize;
            for path in &selected {
                if let Some(position) = index.get(path) {
                    let entry = &entries[*position];
                    if !entry.is_directory {
                        total = total.saturating_add(entry.size);
                    }
                    selected_count += 1;
                }
            }
            format!(
                "{base} — {selected_count} selected ({})",
                format_size(total)
            )
        };
        self.set_status(&text);
        self.update_disk_space();
    }

    fn update_disk_space(&self) {
        if !self.is_active.get() {
            return;
        }
        let path = self.path.borrow().clone();
        match disk_space(path.as_path()) {
            Some((free, total)) => {
                self.disk_status
                    .set_text(&format!("{} free", format_gb(free)));
                self.disk_status.set_tooltip_text(Some(&format!(
                    "{} free of {}",
                    format_gb(free),
                    format_gb(total)
                )));
            }
            None => {
                self.disk_status.set_text("");
                self.disk_status.set_tooltip_text(None);
            }
        }
    }

    fn update_selection_status(&self) {
        if self.is_active.get() {
            self.update_status();
        }
    }

    /// Compress the current selection into a new archive in the current folder.
    fn compress_selection(&self, format: ArchiveFormat) {
        let sources = self.selected_paths();
        if sources.is_empty() {
            return;
        }
        let directory = self.path.borrow().clone();
        let destination = match archive::default_archive_path(&directory, &sources, format) {
            Ok(path) => path,
            Err(error) => {
                show_error(Some(&self.window), &format!("Cannot compress: {error}"));
                return;
            }
        };
        let name = destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let total_bytes: u64 = sources
            .iter()
            .map(|source| transfer_source_bytes(source))
            .sum();
        self.spawn_operation_with_progress("Compressing", move |progress| {
            archive::compress_with_progress(
                &sources,
                &destination,
                format,
                &mut |done, _total, entry| progress(done, Some(total_bytes), entry),
            )
            .map(|_| format!("Created {name}"))
            .map_err(|error| format!("Compression failed: {error}"))
        });
    }

    /// Extract the selected archive, either next to it or into a chosen folder.
    fn extract_selection(&self, choose_folder: bool) {
        let paths = self.selected_paths();
        let [archive_path] = paths.as_slice() else {
            return;
        };
        let archive_path = archive_path.clone();
        let mut destination = self.path.borrow().clone();
        if choose_folder {
            let dialog = gtk::FileChooserNative::new(
                Some("Extract to…"),
                Some(&self.window),
                gtk::FileChooserAction::SelectFolder,
                Some("Extract"),
                Some("Cancel"),
            );
            let _ = dialog.set_current_folder(&destination);
            if dialog.run() != gtk::ResponseType::Accept {
                return;
            }
            match dialog.filename() {
                Some(chosen) => destination = chosen,
                None => return,
            }
        }
        self.spawn_operation_with_progress("Extracting", move |progress| {
            archive::extract_with_progress(
                &archive_path,
                &destination,
                &mut |done, total, entry| progress(done, total, entry),
            )
            .map(|path| format!("Extracted to {}", path.display()))
            .map_err(|error| format!("Extraction failed: {error}"))
        });
    }

    fn drop_paths(&self, destination: PathBuf, paths: Vec<PathBuf>, copy: bool) {
        if paths.is_empty() {
            return;
        }
        if !destination.is_dir() {
            show_error(
                Some(&self.window),
                &format!("{} is not a folder", destination.display()),
            );
            return;
        }

        let trash = TrashContext::default();
        if destination == trash.files_dir() {
            self.spawn_operation("Moving to Trash…", move || {
                let mut count = 0usize;
                for path in paths {
                    trash.trash(&path).map_err(|error| error.to_string())?;
                    count += 1;
                }
                Ok(format!("{count} item(s) moved to Trash"))
            });
            return;
        }

        // Between different devices (local disk vs USB drive, PC vs phone)
        // a drag copies instead of moving: the source stays put, matching
        // other file managers. Same-device drops keep move semantics.
        let copy = copy
            || paths
                .iter()
                .any(|source| cross_device(source, &destination));

        // Plan on the UI thread so the conflict prompt can run before any
        // worker starts touching the filesystem. The worker only receives the
        // resulting transfer list.
        let mut transfers = match plan_drop(&destination, paths, copy) {
            Ok(transfers) => transfers,
            Err(error) => {
                show_error(Some(&self.window), &error);
                return;
            }
        };
        if transfers.is_empty() {
            return;
        }

        let conflicts: Vec<PathBuf> = transfers
            .iter()
            .filter(|transfer| transfer.exists)
            .map(|transfer| transfer.target.clone())
            .collect();
        if !conflicts.is_empty() {
            match ask_replace_conflicts(&self.window, &conflicts) {
                ConflictChoice::Cancel => return,
                ConflictChoice::Skip => transfers.retain(|transfer| !transfer.exists),
                ConflictChoice::Replace => {
                    for transfer in &mut transfers {
                        transfer.replace = transfer.exists;
                    }
                }
            }
        }
        if transfers.is_empty() {
            return;
        }

        let total_bytes: u64 = transfers
            .iter()
            .map(|transfer| transfer_source_bytes(&transfer.source))
            .sum();
        self.spawn_operation_with_progress(
            if copy { "Copying" } else { "Moving" },
            move |progress| {
                let mut done = 0u64;
                let mut count = 0usize;
                for transfer in transfers {
                    let policy = if transfer.replace {
                        ExistingTarget::Replace
                    } else {
                        ExistingTarget::Refuse
                    };
                    let display = transfer
                        .source
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| transfer.target.to_string_lossy().into_owned());
                    progress(done, Some(total_bytes), &display);
                    if copy {
                        ops::copy_path_with_progress(
                            &transfer.source,
                            &transfer.target,
                            policy,
                            &mut |bytes| {
                                done += bytes;
                                progress(done, Some(total_bytes), &display);
                            },
                        )
                        .map_err(|error| error.to_string())?;
                    } else {
                        ops::move_path_with_progress(
                            &transfer.source,
                            &transfer.target,
                            policy,
                            &mut |bytes| {
                                done += bytes;
                                progress(done, Some(total_bytes), &display);
                            },
                        )
                        .map_err(|error| error.to_string())?;
                    }
                    count += 1;
                }
                Ok(if copy {
                    format!("{count} item(s) copied")
                } else {
                    format!("{count} item(s) moved")
                })
            },
        );
    }

    fn spawn_operation<F>(&self, label: &str, operation: F)
    where
        F: FnOnce() -> Result<String, String> + Send + 'static,
    {
        self.set_status(label);
        let page = self.clone();
        let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
        receiver.attach(None, move |result: Result<String, String>| {
            match result {
                Ok(message) => {
                    page.set_status(&message);
                    page.reload();
                    // Trash contents may have changed, so refresh the sidebar
                    // icon between its empty and full variants.
                    if let Some(main) = page.main_window() {
                        main.rebuild_sidebar();
                    }
                }
                Err(error) => {
                    page.set_status("Operation failed");
                    show_error(Some(&page.window), &error);
                }
            }
            glib::ControlFlow::Break
        });
        thread::spawn(move || {
            let _ = sender.send(operation());
        });
    }

    /// Like [`Self::spawn_operation`], but the worker reports byte progress
    /// (cumulative done bytes + current item name) so the status bar can
    /// show a live transfer percentage. Reports are throttled to at most
    /// one per MiB (plus one per item change).
    fn spawn_operation_with_progress<F>(&self, label: &str, operation: F)
    where
        F: FnOnce(&(dyn Fn(u64, Option<u64>, &str) + Send + Sync)) -> Result<String, String>
            + Send
            + 'static,
    {
        self.show_transfer(label, "", Some(0.0));
        let page = self.clone();
        let label = label.to_owned();
        let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
        receiver.attach(None, move |event: TransferEvent| match event {
            TransferEvent::Progress(done, total, name) => {
                let (detail, fraction) = match total {
                    Some(total) if total > 0 => {
                        let fraction = done as f64 / total as f64;
                        (
                            format!("{name} — {:.0}%", (fraction * 100.0).clamp(0.0, 100.0)),
                            Some(fraction),
                        )
                    }
                    _ if done > 0 => (format!("{name} ({})", format_size(done)), None),
                    _ => (format!("{name}…"), None),
                };
                page.show_transfer(&label, &detail, fraction);
                glib::ControlFlow::Continue
            }
            TransferEvent::Done(result) => {
                page.hide_transfer();
                match result {
                    Ok(message) => {
                        page.set_status(&message);
                        page.reload();
                        if let Some(main) = page.main_window() {
                            main.rebuild_sidebar();
                        }
                    }
                    Err(error) => {
                        page.set_status("Operation failed");
                        show_error(Some(&page.window), &error);
                    }
                }
                glib::ControlFlow::Break
            }
        });
        thread::spawn(move || {
            let last = std::sync::Arc::new(std::sync::Mutex::new((0u64, String::new())));
            let progress = {
                let sender = sender.clone();
                let last = std::sync::Arc::clone(&last);
                move |done: u64, total: Option<u64>, name: &str| {
                    let mut last = last.lock().unwrap();
                    let advanced = done >= last.0.saturating_add(1024 * 1024)
                        || total.is_some_and(|total| done >= total);
                    if name != last.1 || advanced {
                        *last = (done, name.to_owned());
                        let _ = sender.send(TransferEvent::Progress(done, total, name.to_owned()));
                    }
                }
            };
            let result = operation(&progress);
            let _ = sender.send(TransferEvent::Done(result));
        });
    }
}

/// Events from a background transfer: throttled byte progress, then the
/// final result.
enum TransferEvent {
    Progress(u64, Option<u64>, String),
    Done(Result<String, String>),
}

/// A validated drag-and-drop transfer waiting to run on a worker thread.
#[derive(Debug)]
struct DropTransfer {
    source: PathBuf,
    target: PathBuf,
    /// The target already existed when the drop was planned.
    exists: bool,
    /// Overwrite an existing target; only set after the user confirms.
    replace: bool,
}

enum ConflictChoice {
    Replace,
    Skip,
    Cancel,
}

/// Resolve drop sources into destination paths without modifying anything.
/// Keeping this on the caller's thread lets the UI ask about conflicts before
/// a background worker starts copying or moving files.
/// Whether `source` lives on a different filesystem than the destination
/// directory, by comparing device ids. Unknown on error (treated as same).
fn cross_device(source: &Path, destination_dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let source_dir = source.parent().unwrap_or(source);
    match (fs::metadata(source_dir), fs::metadata(destination_dir)) {
        (Ok(source_meta), Ok(destination_meta)) => source_meta.dev() != destination_meta.dev(),
        _ => false,
    }
}

fn plan_drop(
    destination: &Path,
    paths: Vec<PathBuf>,
    copy: bool,
) -> Result<Vec<DropTransfer>, String> {
    let mut transfers = Vec::new();
    let mut seen = HashSet::new();
    for source in paths {
        // Dropping an item back into its own folder is a no-op, and duplicate
        // URIs in the drag payload must not be processed twice.
        if source.parent() == Some(destination) || source == destination {
            continue;
        }
        if !seen.insert(source.clone()) {
            continue;
        }
        if !copy {
            if let (Ok(canonical_source), Ok(canonical_destination)) =
                (fs::canonicalize(&source), fs::canonicalize(destination))
            {
                if canonical_destination.starts_with(&canonical_source) {
                    return Err(format!("Cannot move {} into itself", source.display()));
                }
            }
        }
        let name = source
            .file_name()
            .ok_or_else(|| format!("{} has no file name", source.display()))?;
        let target = destination.join(name);
        let exists = fs::symlink_metadata(&target).is_ok();
        transfers.push(DropTransfer {
            source,
            target,
            exists,
            replace: false,
        });
    }
    Ok(transfers)
}

fn token2_cancelled(page: &BrowserPage) -> bool {
    page.cancel
        .borrow()
        .as_ref()
        .map(ScanCancellation::is_cancelled)
        .unwrap_or(false)
}

impl BrowserPage {
    fn stop_directory_watch(&self) {
        *self.dir_monitor.borrow_mut() = None;
        self.reload_pending.set(false);
        self.monitor_batch.borrow_mut().clear();
        self.monitor_full.set(false);
    }

    fn watch_directory(&self, directory: &Path) {
        self.stop_directory_watch();
        if self.search_mode.get() {
            return;
        }
        let file = gio::File::for_path(directory);
        let monitor = match file
            .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
        {
            Ok(monitor) => monitor,
            Err(_) => return,
        };
        let this = self.clone();
        monitor.connect_changed(move |_, file, other, event| {
            use gio::FileMonitorEvent;
            match event {
                FileMonitorEvent::Changed
                | FileMonitorEvent::ChangesDoneHint
                | FileMonitorEvent::Deleted
                | FileMonitorEvent::Created
                | FileMonitorEvent::AttributeChanged
                | FileMonitorEvent::MovedIn
                | FileMonitorEvent::MovedOut
                | FileMonitorEvent::Renamed
                | FileMonitorEvent::Moved => {}
                FileMonitorEvent::Unmounted | FileMonitorEvent::PreUnmount => {
                    this.monitor_full.set(true);
                }
                _ => return,
            }
            if this.search_mode.get() {
                return;
            }
            if let Some(path) = file.path() {
                this.monitor_batch.borrow_mut().push(path);
            }
            if let Some(other) = other {
                if let Some(path) = other.path() {
                    this.monitor_batch.borrow_mut().push(path);
                }
            }
            // Coalesce bursts (downloads write many chunks) into one batch.
            if this.reload_pending.get() {
                return;
            }
            this.reload_pending.set(true);
            let this2 = this.clone();
            glib::timeout_add_local(std::time::Duration::from_millis(200), move || {
                // If watch was stopped/replaced, skip the stale batch.
                if !this2.reload_pending.replace(false) {
                    return glib::ControlFlow::Break;
                }
                this2.process_monitor_batch();
                glib::ControlFlow::Break
            });
        });
        *self.dir_monitor.borrow_mut() = Some(monitor);
    }

    /// Apply one coalesced batch of monitor events. Changed children are
    /// upserted/removed incrementally so selection and scroll survive;
    /// anything ambiguous (the directory itself changed, unmount, a
    /// still-loading view, or a bulk burst) falls back to a full reload.
    fn process_monitor_batch(&self) {
        let batch = std::mem::take(&mut *self.monitor_batch.borrow_mut());
        let full = self.monitor_full.replace(false);
        if batch.is_empty() && !full {
            return;
        }
        if self.search_mode.get() {
            return;
        }
        let populating = self.populate_index.get() < self.entries.borrow().len();
        let distinct: HashSet<&PathBuf> = batch.iter().collect();
        if full || populating || distinct.len() > 128 {
            self.reload();
            return;
        }
        let dir = self.path.borrow().clone();
        let mut needs_reload = false;
        for path in distinct {
            if *path == dir {
                needs_reload = true;
                break;
            }
            if path.parent() == Some(dir.as_path()) {
                self.upsert_entry(path);
            }
        }
        if needs_reload {
            self.reload();
            return;
        }
        self.sync_empty_state();
        self.update_status();
    }

    /// Re-scan one child path and insert, update, hide, or remove its entry
    /// to match what is actually on disk now.
    fn upsert_entry(&self, path: &Path) {
        let visible = FileEntry::from_path(path.to_path_buf())
            .ok()
            .filter(|entry| {
                let mut filter = HiddenFilter::default();
                filter.set(self.hidden.get());
                filter.should_show(&entry.name.to_string_lossy())
            });
        match visible {
            Some(entry) => self.insert_or_update_entry(entry),
            None => self.remove_entry(path),
        }
    }

    fn insert_or_update_entry(&self, entry: FileEntry) {
        let existing = self.entry_index.borrow().get(&entry.path).copied();
        match existing {
            None => {
                let index = insertion_index(&self.entries.borrow(), &entry, self.sort.get(), None);
                self.insert_entry_at(entry, index);
            }
            Some(old_index) => {
                let new_index = insertion_index(
                    &self.entries.borrow(),
                    &entry,
                    self.sort.get(),
                    Some(old_index),
                );
                if new_index == old_index {
                    self.entries.borrow_mut()[old_index] = entry.clone();
                    self.update_row(&entry, old_index);
                } else {
                    let was_selected = self.entry_is_selected(old_index);
                    self.remove_entry_at(old_index);
                    self.insert_entry_at(entry, new_index);
                    if was_selected {
                        self.select_entry_at(new_index);
                    }
                }
            }
        }
    }

    fn insert_entry_at(&self, entry: FileEntry, index: usize) {
        self.entries.borrow_mut().insert(index, entry.clone());
        self.rebuild_entry_index_from(index);
        self.insert_row(&entry, index);
    }

    fn remove_entry(&self, path: &Path) {
        // End the index borrow before mutating it in remove_entry_at;
        // holding it across the call panics (RefCell already borrowed).
        let index = self.entry_index.borrow().get(path).copied();
        if let Some(index) = index {
            self.remove_entry_at(index);
        }
    }

    fn remove_entry_at(&self, index: usize) {
        if index >= self.entries.borrow().len() {
            return;
        }
        let removed = self.entries.borrow_mut().remove(index).path;
        self.entry_index.borrow_mut().remove(&removed);
        self.rebuild_entry_index_from(index);
        if let Some(iter) = row_iter(&self.icon_store, index) {
            self.icon_store.remove(&iter);
        }
        if let Some(iter) = row_iter(&self.list_store, index) {
            self.list_store.remove(&iter);
        }
    }

    fn rebuild_entry_index_from(&self, start: usize) {
        let entries = self.entries.borrow();
        let mut index = self.entry_index.borrow_mut();
        for (position, entry) in entries.iter().enumerate().skip(start) {
            index.insert(entry.path.clone(), position);
        }
    }

    fn entry_is_selected(&self, index: usize) -> bool {
        let wanted = index as i32;
        self.icon_view
            .selected_items()
            .iter()
            .any(|path| path.indices().first() == Some(&wanted))
            || self
                .list_view
                .selection()
                .selected_rows()
                .0
                .iter()
                .any(|path| path.indices().first() == Some(&wanted))
    }

    fn select_entry_at(&self, index: usize) {
        if let Some(iter) = row_iter(&self.icon_store, index) {
            if let Some(path) = self.icon_store.path(&iter) {
                self.icon_view.select_path(&path);
            }
        }
        if let Some(iter) = row_iter(&self.list_store, index) {
            if let Some(path) = self.list_store.path(&iter) {
                self.list_view.selection().select_path(&path);
            }
        }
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

fn toolbar_button(icon: &str, tooltip: &str) -> Button {
    let button = Button::from_icon_name(Some(icon), IconSize::Button);
    button.set_relief(ReliefStyle::None);
    button.set_focus_on_click(false);
    button.set_tooltip_text(Some(tooltip));
    button.style_context().add_class("flat");
    button
}

fn menu_item(label: &str, accelerator: &str) -> gtk::MenuItem {
    let item = gtk::MenuItem::with_label(label);
    if !accelerator.is_empty() {
        item.set_tooltip_text(Some(accelerator));
    }
    item
}

/// "Copy Path" submenu: plain paths for a terminal, or URIs. With `fixed`
/// set the given path is copied; otherwise the page's current selection is.
/// "Open With" submenu for a file: the default application first, then
/// every shown app that supports the file's MIME type, then the system
/// application chooser.
/// Mount operation that answers GVFS credential prompts with a dialog
/// (passwords, and host-key/confirmation questions via ask-question).
fn remote_mount_operation(parent: &ApplicationWindow) -> gio::MountOperation {
    let op = gio::MountOperation::new();
    let window = parent.clone();
    op.connect_ask_password(move |op, message, default_user, default_domain, _flags| {
        // Host-key verification (SSH) also arrives here with no usable
        // credentials: show the message and let the user confirm/abort
        // rather than a username/password form.
        let lower = message.to_lowercase();
        let confirm_only = lower.contains("fingerprint")
            || lower.contains("known host")
            || lower.contains("authenticity");
        let dialog = gtk::Dialog::with_buttons(
            Some(if confirm_only {
                "Confirm connection"
            } else {
                "Authentication required"
            }),
            Some(&window),
            DialogFlags::MODAL,
            &[
                ("Cancel", ResponseType::Cancel),
                (
                    if confirm_only { "Continue" } else { "Connect" },
                    ResponseType::Ok,
                ),
            ],
        );
        dialog.set_default_size(420, 160);
        let content = dialog.content_area();
        content.set_spacing(6);
        content.set_margin(12);

        if !message.is_empty() {
            let label = Label::new(Some(message));
            label.set_halign(Align::Start);
            label.set_line_wrap(true);
            label.set_selectable(true);
            content.add(&label);
        }
        let user_entry = Entry::new();
        user_entry.set_text(default_user);
        user_entry.set_placeholder_text(Some("Username"));
        let pass_entry = Entry::new();
        pass_entry.set_placeholder_text(Some("Password"));
        pass_entry.set_visibility(false);
        pass_entry.set_activates_default(true);
        let domain_entry = Entry::new();
        domain_entry.set_text(default_domain);
        domain_entry.set_placeholder_text(Some("Domain"));
        if !confirm_only {
            content.add(&user_entry);
            content.add(&pass_entry);
            if !default_domain.is_empty() {
                content.add(&domain_entry);
            }
        }
        dialog.show_all();
        dialog.set_default_response(ResponseType::Ok);
        let response = dialog.run();
        dialog.close();
        if response == ResponseType::Ok {
            if !confirm_only {
                op.set_username(Some(&user_entry.text()));
                op.set_password(Some(&pass_entry.text()));
                op.set_password_save(gio::PasswordSave::ForSession);
            }
            op.reply(gio::MountOperationResult::Handled);
        } else {
            op.reply(gio::MountOperationResult::Unhandled);
        }
    });
    op
}

/// Mount a remote location URI through GVFS (SFTP/FTP/SMB/WebDAV/NFS).
/// On success the mount appears in the sidebar via VolumeMonitor signals.
fn mount_remote_uri(uri: &str, window: &ApplicationWindow) {
    let file = gio::File::for_uri(uri);
    let op = remote_mount_operation(window);
    let error_window = window.clone();
    file.mount_enclosing_volume(
        gio::MountMountFlags::NONE,
        Some(&op),
        gio::Cancellable::NONE,
        move |result| {
            if let Err(error) = result {
                show_error(
                    Some(&error_window),
                    &format!("Cannot connect to remote folder: {error}"),
                );
            }
        },
    );
}

/// "Connect to Remote Folder" dialog: protocol, server, port, folder,
/// username, password, and anonymous toggle.
fn show_connect_remote(parent: &ApplicationWindow) {
    let dialog = gtk::Dialog::with_buttons(
        Some("Connect to Remote Folder"),
        Some(parent),
        DialogFlags::MODAL,
        &[
            ("Cancel", ResponseType::Cancel),
            ("Connect", ResponseType::Ok),
        ],
    );
    dialog.set_default_size(420, 200);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin(12);

    let protocols = [
        ("SSH / SFTP", "sftp", 22),
        ("FTP", "ftp", 21),
        ("Windows share (SMB)", "smb", 445),
        ("WebDAV", "dav", 80),
        ("WebDAV (secure)", "davs", 443),
        ("NFS", "nfs", 2049),
    ];
    let combo = gtk::ComboBoxText::new();
    for (label, _, _) in &protocols {
        combo.append_text(label);
    }
    combo.set_active(Some(0));

    let server = Entry::new();
    server.set_placeholder_text(Some("Server (host or IP)"));
    server.set_hexpand(true);
    let port = Entry::new();
    port.set_placeholder_text(Some("Port"));
    port.set_width_chars(6);
    let folder = Entry::new();
    folder.set_placeholder_text(Some("Folder (optional)"));
    folder.set_hexpand(true);
    let username = Entry::new();
    username.set_placeholder_text(Some("Username (optional)"));
    let password = Entry::new();
    password.set_placeholder_text(Some("Password (optional)"));
    password.set_visibility(false);
    password.set_activates_default(true);
    let anonymous = gtk::CheckButton::with_label("Connect anonymously");
    let this_combo_port = port.clone();
    let this_combo_index = combo.clone();
    combo.connect_changed(move |combo| {
        let index = combo.active().unwrap_or(0) as usize;
        if let Some((_, _, default_port)) = protocols.get(index) {
            this_combo_port.set_text(&default_port.to_string());
        }
        let _ = index;
        let _ = &this_combo_index;
    });
    port.set_text("22");

    content.add(&combo);
    for entry in [&server, &port, &folder, &username, &password] {
        content.add(entry);
    }
    content.add(&anonymous);

    dialog.show_all();
    dialog.set_default_response(ResponseType::Ok);
    let accepted = dialog.run() == ResponseType::Ok;
    let uri = if accepted {
        let index = combo.active().unwrap_or(0) as usize;
        let (_, scheme, _) = protocols[index];
        let host = server.text().trim().to_owned();
        let port_text = port.text().trim().to_owned();
        let folder_text = folder.text().trim().to_owned();
        let user = username.text().trim().to_owned();
        let pass = password.text().to_owned();
        let anonymous = anonymous.is_active();
        if host.is_empty() {
            None
        } else {
            let mut authority = String::new();
            if !anonymous && !user.is_empty() {
                authority.push_str(&format!("{}@", percent_encode_userinfo(&user)));
            }
            authority.push_str(&host);
            if !port_text.is_empty() {
                authority.push_str(&format!(":{port_text}"));
            }
            let mut uri = format!("{scheme}://{authority}");
            if !folder_text.is_empty() {
                let folder_text = folder_text.trim_start_matches('/');
                uri.push('/');
                uri.push_str(folder_text);
            }
            let _ = pass; // password is collected by the mount operation
            Some(uri)
        }
    } else {
        None
    };
    dialog.close();
    if let Some(uri) = uri {
        mount_remote_uri(&uri, parent);
    } else if accepted {
        show_error(Some(parent), "Please enter a server name.");
    }
}

/// Percent-encode userinfo (keep unreserved + sub-delims, encode the rest).
fn percent_encode_userinfo(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if unreserved {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn open_with_menu_item(
    window: &ApplicationWindow,
    path: &Path,
    configured_terminal: &str,
) -> gtk::MenuItem {
    let item = gtk::MenuItem::with_label("Open With");
    let submenu = gtk::Menu::new();

    // Guess from the basename only: guessing from the full path can pick
    // odd specializations (notes.txt -> text/x-log), which no app lists.
    let (mime, _) = gio::content_type_guess(path.file_name().map(Path::new), &[]);
    let default = gio::AppInfo::default_for_type(&mime, true);
    let mut apps: Vec<gio::AppInfo> = gio::AppInfo::all()
        .into_iter()
        .filter(|app| {
            app.should_show()
                && app.supported_types().iter().any(|supported| {
                    // Exact, wildcard, or subclass (e.g. text/x-log is-a
                    // text/plain) matches all count.
                    supported.as_str() == mime.as_str()
                        || (supported.ends_with("/*")
                            && mime.starts_with(&format!("{}/", &supported[..supported.len() - 2])))
                        || gio::content_type_is_a(&mime, supported)
                })
        })
        .collect();
    apps.sort_by_key(|app| app.name().to_lowercase());
    if let Some(default) = &default {
        apps.retain(|app| app.id() != default.id());
        apps.insert(0, default.clone());
    }

    let file = gio::File::for_path(path);
    for app in apps.into_iter().take(12) {
        let name = app.name().to_string();
        let entry = menu_item(&name, "");
        let launch_file = file.clone();
        let error_window = window.clone();
        let configured = configured_terminal.to_owned();
        entry.connect_activate(move |_| {
            launch_app_on_file(&app, &launch_file, &error_window, &configured);
        });
        submenu.append(&entry);
    }

    submenu.append(&gtk::SeparatorMenuItem::new());
    let other = menu_item("Other Application…", "");
    let chooser_window = window.clone();
    let chooser_path = path.to_path_buf();
    let chooser_terminal = configured_terminal.to_owned();
    other.connect_activate(move |_| {
        let window = chooser_window.clone();
        let path = chooser_path.clone();
        let configured_terminal = chooser_terminal.clone();
        // Open after the menu has popped down so its grab cannot swallow
        // the modal chooser (same pattern as Preferences/About).
        glib::idle_add_local_once(move || {
            let file = gio::File::for_path(&path);
            let dialog = gtk::AppChooserDialog::new(Some(&window), DialogFlags::MODAL, &file);
            dialog.set_title("Open With");
            let response = dialog.run();
            if response == ResponseType::Ok {
                if let Some(app) = dialog.app_info() {
                    launch_app_on_file(&app, &file, &window, &configured_terminal);
                }
            }
            dialog.close();
        });
    });
    submenu.append(&other);

    item.set_submenu(Some(&submenu));
    item
}

fn copy_path_submenu(page: BrowserPage, fixed: Option<PathBuf>) -> gtk::MenuItem {
    let item = gtk::MenuItem::with_label("Copy Path");
    let submenu = gtk::Menu::new();
    for (label, as_uri) in [("Path", false), ("Path as URI", true)] {
        let entry = gtk::MenuItem::with_label(label);
        let page = page.clone();
        let fixed = fixed.clone();
        entry.connect_activate(move |_| {
            let paths = match &fixed {
                Some(path) => vec![path.clone()],
                None => page.selected_paths(),
            };
            page.copy_paths_to_clipboard(&paths, as_uri);
        });
        submenu.append(&entry);
    }
    item.set_submenu(Some(&submenu));
    item
}

fn drop_targets() -> [TargetEntry; 2] {
    [
        TargetEntry::new(
            DND_URI_TARGET,
            TargetFlags::SAME_APP | TargetFlags::OTHER_APP,
            DND_TARGET_INFO,
        ),
        TargetEntry::new(DND_XDS_TARGET, TargetFlags::OTHER_APP, DND_XDS_INFO),
    ]
}

/// Read the basename an XDS source suggests, from its window property.
fn xds_suggested_name(source: &gdk::Window) -> Option<String> {
    let atom = gdk::Atom::intern(DND_XDS_TARGET);
    let text = gdk::Atom::intern("text/plain");
    let (_, _, bytes) = gdk::property_get(source, &atom, &text, 0, 1024, 0)?;
    let name = String::from_utf8(bytes).ok()?;
    let name = name.trim_end_matches('\0').to_owned();
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        None
    } else {
        Some(name)
    }
}

fn xds_set_target_path(source: &gdk::Window, chosen: &Path) {
    let atom = gdk::Atom::intern(DND_XDS_TARGET);
    let text = gdk::Atom::intern("text/plain");
    let uri = bookmarks::path_to_uri(chosen);
    gdk::property_change(
        source,
        &atom,
        &text,
        8,
        gdk::PropMode::Replace,
        gdk::ChangeData::UChars(uri.as_bytes()),
    );
}

fn xds_clear_target(source: &gdk::Window) {
    let atom = gdk::Atom::intern(DND_XDS_TARGET);
    let text = gdk::Atom::intern("text/plain");
    gdk::property_change(
        source,
        &atom,
        &text,
        8,
        gdk::PropMode::Replace,
        gdk::ChangeData::UChars(&[]),
    );
}

/// First non-existing path for `name` inside `dir` ("name (1).ext", ...).
fn free_dest_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if fs::symlink_metadata(&candidate).is_err() {
        return candidate;
    }
    let stem = Path::new(name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_owned());
    let extension = Path::new(name)
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_default();
    for index in 1..10_000u32 {
        let candidate = dir.join(format!("{stem} ({index}){extension}"));
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    candidate
}

/// Prepare an XDS direct-save drop into `dest_dir`: pick a free filename
/// from the source's suggestion and advertise its full URI on the source
/// window, before any data is requested.
fn xds_prepare(source: &gdk::Window, dest_dir: &Path) -> bool {
    if !dest_dir.is_dir() {
        return false;
    }
    let Some(name) = xds_suggested_name(source) else {
        return false;
    };
    let chosen = free_dest_path(dest_dir, &name);
    xds_set_target_path(source, &chosen);
    true
}

/// Parse a configured terminal command into program + args for `dir`.
/// `{dir}` in any argument is replaced with the folder path; without a
/// placeholder, a working-directory flag is appended for known terminals
/// (others inherit the directory as the child process's cwd).
fn terminal_command_candidate(command: &str, dir: &Path) -> Option<(OsString, Vec<OsString>)> {
    let mut parts = command.split_whitespace();
    let program = parts.next()?;
    let has_placeholder = command.contains("{dir}");
    let mut args: Vec<OsString> = parts
        .map(|arg| arg.replace("{dir}", &dir.to_string_lossy()).into())
        .collect();
    if !has_placeholder {
        let base = Path::new(program)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.to_owned());
        if matches!(base.as_str(), "st" | "st-rust") {
            // st-family terminals start the shell in $HOME regardless
            // of the inherited cwd, so enter via -e and cd first.
            args.extend([
                "-e".into(),
                "sh".into(),
                "-c".into(),
                "cd -- \"$1\"; \"${SHELL:-sh}\"; kill -TERM \"$PPID\" 2>/dev/null".into(),
                "sh".into(),
                dir.as_os_str().to_os_string(),
            ]);
            return Some((OsString::from(program), args));
        }
        append_terminal_cwd_args(&base, &mut args, dir);
    }
    Some((OsString::from(program), args))
}

/// Append the working-directory flag `base` understands (nothing for
/// terminals that simply inherit the child process's cwd).
fn append_terminal_cwd_args(base: &str, args: &mut Vec<OsString>, dir: &Path) {
    match base {
        "gnome-terminal" | "mate-terminal" | "xfce4-terminal" | "lxterminal" | "tilix" | "foot" => {
            let mut arg = OsString::from("--working-directory=");
            arg.push(dir);
            args.push(arg);
        }
        "konsole" => {
            args.push("--workdir".into());
            args.push(dir.as_os_str().to_os_string());
        }
        "alacritty" => {
            args.push("--working-directory".into());
            args.push(dir.as_os_str().to_os_string());
        }
        "kitty" => {
            args.push("--directory".into());
            args.push(dir.as_os_str().to_os_string());
        }
        "wezterm" if args.is_empty() => {
            *args = vec![
                "start".into(),
                "--cwd".into(),
                dir.as_os_str().to_os_string(),
            ];
        }
        _ => {}
    }
}

fn program_in_path(program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    use std::os::unix::fs::PermissionsExt;
    env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let candidate = dir.join(program);
                candidate
                    .metadata()
                    .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// Terminal (program, args-before-command, basename) for running a command
/// inside a terminal in `dir`: configured terminal first, then `$TERMINAL`,
/// then the first installed known terminal.
fn terminal_prefix(dir: &Path, configured: &str) -> Option<(OsString, Vec<OsString>, String)> {
    let from_command = |command: &str| -> Option<(OsString, Vec<OsString>, String)> {
        let mut parts = command.split_whitespace();
        let program = parts.next()?;
        let has_placeholder = command.contains("{dir}");
        let mut args: Vec<OsString> = parts
            .map(|arg| arg.replace("{dir}", &dir.to_string_lossy()).into())
            .collect();
        let base = Path::new(program)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.to_owned());
        if matches!(base.as_str(), "st" | "st-rust") && !has_placeholder {
            // The editor argv appended by the caller becomes the -e
            // command's "$@" tail, run after cd-ing to `dir`.
            args.extend([
                "-e".into(),
                "sh".into(),
                "-c".into(),
                // Not exec: kill our parent st-rust once the editor
                // exits; it lingers after its command ends.
                "cd -- \"$1\"; shift; \"$@\"; kill -TERM \"$PPID\" 2>/dev/null".into(),
                "sh".into(),
                dir.as_os_str().to_os_string(),
            ]);
        } else if !has_placeholder {
            append_terminal_cwd_args(&base, &mut args, dir);
        }
        Some((OsString::from(program), args, base))
    };

    if let Some(prefix) = from_command(configured) {
        return Some(prefix);
    }
    if let Ok(env_terminal) = env::var("TERMINAL") {
        if let Some(prefix) = from_command(&env_terminal) {
            return Some(prefix);
        }
    }
    for name in [
        "x-terminal-emulator",
        "gnome-terminal",
        "konsole",
        "xfce4-terminal",
        "mate-terminal",
        "lxterminal",
        "tilix",
        "alacritty",
        "kitty",
        "foot",
        "wezterm",
        "st-rust",
        "st",
        "urxvt",
        "terminator",
        "xterm",
    ] {
        if program_in_path(name) {
            return from_command(name);
        }
    }
    None
}

/// Whether `app` needs a terminal to run (desktop entry `Terminal=true`,
/// or a known TUI program when the entry doesn't say).
fn app_needs_terminal(app: &gio::AppInfo) -> bool {
    if let Some(desktop) = app.downcast_ref::<gio::DesktopAppInfo>() {
        if let Some(value) = desktop.string("Terminal") {
            return value == "true";
        }
    }
    let exe = app
        .commandline()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    matches!(
        exe.as_str(),
        "nvim" | "vim" | "vi" | "nano" | "hx" | "helix" | "kak" | "micro" | "joe" | "ed" | "emacs"
    )
}

/// Run `app` on `file` inside the default terminal. Needed because GLib
/// can only do this itself when a default `x-terminal-emulator` app is
/// registered; when none is (e.g. st-rust declares no such MIME type),
/// GLib fails with "Unable to find terminal required for application".
/// Tokenize a desktop-entry Exec string (whitespace split with double
/// quotes and backslash escapes, per the Desktop Entry Spec).
fn split_exec(command: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut started = false;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if in_quotes => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    started = true;
                }
            }
            '"' => {
                in_quotes = !in_quotes;
                started = true;
            }
            ' ' | '\t' if !in_quotes => {
                if started || !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            _ => {
                current.push(c);
                started = true;
            }
        }
    }
    if started || !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Expand an Exec command line for one file: `%f`/`%F` become the path,
/// `%u`/`%U` the URI, `%%` a literal percent, other field codes are dropped.
fn editor_argv(commandline: &str, path: &Path, uri: &str) -> Vec<OsString> {
    let mut argv = Vec::new();
    for token in split_exec(commandline) {
        if token == "%f" || token == "%F" {
            argv.push(path.as_os_str().to_os_string());
            continue;
        }
        if token == "%u" || token == "%U" {
            argv.push(uri.into());
            continue;
        }
        let mut expanded = String::new();
        let mut chars = token.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                expanded.push(c);
                continue;
            }
            match chars.next() {
                Some('%') => expanded.push('%'),
                Some('f') | Some('F') => expanded.push_str(&path.to_string_lossy()),
                Some('u') | Some('U') => expanded.push_str(uri),
                Some(_) => {}
                None => expanded.push('%'),
            }
        }
        if !expanded.is_empty() {
            argv.push(expanded.into());
        }
    }
    argv
}

/// Spawn `command` and reap it on a helper thread so exited terminals
/// don't linger as zombies (we otherwise drop the `Child` handle).
fn spawn_reaping(command: &mut std::process::Command) -> std::io::Result<()> {
    let mut child = command.spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn launch_in_default_terminal(
    app: &gio::AppInfo,
    file: &gio::File,
    configured_terminal: &str,
) -> bool {
    let Some(path) = file.path() else {
        return false;
    };
    let Some(dir) = path.parent().map(Path::to_path_buf) else {
        return false;
    };
    let Some(commandline) = app.commandline() else {
        return false;
    };
    // g_app_info_get_commandline returns the raw Exec string (field codes
    // included, e.g. "nvim %F"), so tokenize and expand it ourselves.
    let uri = bookmarks::path_to_uri(&path);
    let editor_argv = editor_argv(&commandline.to_string_lossy(), &path, &uri);
    if editor_argv.is_empty() {
        return false;
    }
    let Some((program, mut args, base)) = terminal_prefix(&dir, configured_terminal) else {
        return false;
    };
    match base.as_str() {
        "st" | "st-rust" | "kitty" | "foot" | "wezterm" => {
            // Prefix already ends where the command goes, or the terminal
            // runs trailing args as the command directly.
        }
        "gnome-terminal" | "mate-terminal" => args.push("--".into()),
        "terminator" => args.push("-x".into()),
        _ => args.push("-e".into()),
    }
    args.extend(editor_argv);
    let mut command = std::process::Command::new(&program);
    command.args(&args).current_dir(&dir);
    spawn_reaping(&mut command).is_ok()
}

/// Launch `app` on `file`, wrapping terminal applications in the default
/// terminal so TUI editors (nvim, vim, ...) get a TTY.
fn launch_app_on_file(
    app: &gio::AppInfo,
    file: &gio::File,
    window: &ApplicationWindow,
    configured_terminal: &str,
) {
    if app_needs_terminal(app) && launch_in_default_terminal(app, file, configured_terminal) {
        return;
    }
    let context = gio::AppLaunchContext::new();
    if let Err(error) = app.launch(std::slice::from_ref(file), Some(&context)) {
        show_error(
            Some(window),
            &format!("Cannot open with {}: {error}", app.name()),
        );
    }
}

fn uri_targets() -> [TargetEntry; 1] {
    [TargetEntry::new(
        DND_URI_TARGET,
        TargetFlags::SAME_APP | TargetFlags::OTHER_APP,
        DND_TARGET_INFO,
    )]
}

fn add_place(store: &ListStore, theme: &gtk::IconTheme, label: &str, path: &Path, icon_name: &str) {
    let uri = bookmarks::path_to_uri(path);
    add_place_uri(store, theme, label, &uri, icon_name);
}

fn add_place_uri(
    store: &ListStore,
    theme: &gtk::IconTheme,
    label: &str,
    uri: &str,
    icon_name: &str,
) {
    let icon = load_theme_icon(theme, icon_name, SIDEBAR_ICON_PX)
        .or_else(|| load_theme_icon(theme, "folder", SIDEBAR_ICON_PX))
        .unwrap_or_else(|| blank_pixbuf(SIDEBAR_ICON_PX));
    store.insert_with_values(None, &[(0, &icon), (1, &label), (2, &uri)]);
}

/// Sidebar URI prefix for unmounted volumes (they have no path yet).
const VOLUME_URI_PREFIX: &str = "volume://";

/// Stable sidebar key for a volume, derived from its unix-device identifier
/// (falling back to its name) and URI-escaped.
fn volume_uri(volume: &gio::Volume) -> String {
    let key = volume
        .identifier("unix-device")
        .or_else(|| volume.identifier("class"))
        .map(|value| value.to_string())
        .unwrap_or_else(|| volume.name().to_string());
    format!(
        "{VOLUME_URI_PREFIX}{}",
        glib::uri_escape_string(&key, Option::<&str>::None, true)
    )
}

fn find_volume_by_uri(uri: &str) -> Option<gio::Volume> {
    if !uri.starts_with(VOLUME_URI_PREFIX) {
        return None;
    }
    gio::VolumeMonitor::get()
        .volumes()
        .into_iter()
        .find(|volume| volume_uri(volume) == uri)
}

/// Android phones appear as GVFS `mtp:` mounts and iPhones/iPads as `afc:`
/// mounts (libimobiledevice via GVFS); both surface here as local FUSE paths.
fn mount_is_phone(mount: &gio::Mount) -> bool {
    let root = mount.root().uri().to_string().to_lowercase();
    if root.starts_with("mtp:")
        || root.starts_with("afc:")
        || root.starts_with("gphoto2:")
        || root.contains("/mtp:")
        || root.contains("/afc:")
    {
        return true;
    }
    let name = mount.name().to_lowercase();
    name.contains("iphone") || name.contains("ipad")
}

fn mount_icon_name(mount: &gio::Mount) -> String {
    if mount_is_phone(mount) {
        return "phone".to_string();
    }
    let icon = mount.icon();
    if let Some(themed) = icon.downcast_ref::<gio::ThemedIcon>() {
        for name in themed.names() {
            if !name.trim().is_empty() {
                return name.to_string();
            }
        }
    }
    "drive-removable-media".to_string()
}

fn volume_icon_name(volume: &gio::Volume) -> String {
    let name = volume.name().to_lowercase();
    if name.contains("iphone") || name.contains("ipad") {
        return "phone".to_string();
    }
    let icon = volume.icon();
    if let Some(themed) = icon.downcast_ref::<gio::ThemedIcon>() {
        for name in themed.names() {
            if !name.trim().is_empty() {
                return name.to_string();
            }
        }
    }
    "drive-removable-media".to_string()
}

/// Iterator for row `index` in `store`, or `None` when past the end
/// (which `insert_with_values` treats as append).
fn row_iter(store: &ListStore, index: usize) -> Option<gtk::TreeIter> {
    if index > i32::MAX as usize {
        return None;
    }
    store.iter_nth_child(None, index as i32)
}

fn sidebar_contains(store: &ListStore, path: &Path) -> bool {
    let uri = bookmarks::path_to_uri(path);
    // Index-based iteration avoids relying on `iter_next` mutating a borrowed
    // `TreeIter`; that pattern was observed to spin under release builds.
    let count = store.iter_n_children(None);
    for index in 0..count.max(0) {
        let Some(current) = store.iter_nth_child(None, index) else {
            break;
        };
        if store.value(&current, 2).get::<String>().ok().as_deref() == Some(uri.as_str()) {
            return true;
        }
    }
    false
}

fn load_theme_icon(theme: &gtk::IconTheme, name: &str, size: i32) -> Option<gdk_pixbuf::Pixbuf> {
    theme
        .load_icon(name, size, gtk::IconLookupFlags::FORCE_SIZE)
        .ok()
        .flatten()
}

/// Thumbnail fallback for formats gdk-pixbuf cannot decode here (HEIF/AVIF
/// without the heif loader, TIFF without the tiff loader, ...): convert with
/// the first available external tool (`heif-convert`, ImageMagick, then
/// ffmpeg) into a temp PNG and load that. Results land in the caller's
/// in-memory thumbnail cache, so conversion happens once per file.
fn convert_thumbnail(path: &Path, px: i32) -> Option<gdk_pixbuf::Pixbuf> {
    use std::process::{Command, Stdio};

    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!(
        "pcmanfm-rs-thumb-{}-{stamp}.png",
        std::process::id()
    ));

    let mut attempts: Vec<Command> = Vec::new();
    if matches!(
        extension.as_str(),
        "heic" | "heif" | "heics" | "heifs" | "avif" | "avifs"
    ) {
        let mut command = Command::new("heif-convert");
        command
            .arg("--quiet")
            .arg(path)
            .arg(&tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        attempts.push(command);
    }
    for program in ["magick", "convert"] {
        let mut command = Command::new(program);
        command
            .arg(format!("{}[0]", path.display()))
            .arg("-resize")
            .arg(format!("{px}x{px}"))
            .arg(&tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        attempts.push(command);
    }
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg
        .args(["-v", "error", "-y", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={px}:{px}:force_original_aspect_ratio=decrease"),
        ])
        .arg(&tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    attempts.push(ffmpeg);

    for mut command in attempts {
        let ok = command
            .status()
            .map(|status| status.success() && tmp.exists())
            .unwrap_or(false);
        if !ok {
            let _ = fs::remove_file(&tmp);
            continue;
        }
        let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(&tmp, px, px, true).ok();
        let _ = fs::remove_file(&tmp);
        if pixbuf.is_some() {
            return pixbuf;
        }
    }
    None
}

fn load_icon(
    state: &AppState,
    entry: &FileEntry,
    thumbnail: bool,
    icon_px: i32,
    thumbnail_px: i32,
) -> gdk_pixbuf::Pixbuf {
    if thumbnail && !entry.is_directory && is_image(&entry.path) {
        let cached = state
            .thumbnail_cache
            .borrow()
            .get(&entry.path)
            .filter(|(modified, size, _)| *modified == entry.modified && *size == thumbnail_px)
            .map(|(_, _, pixbuf)| pixbuf.clone());
        if let Some(pixbuf) = cached {
            return pixbuf;
        }
        let loaded =
            gdk_pixbuf::Pixbuf::from_file_at_scale(&entry.path, thumbnail_px, thumbnail_px, true)
                .ok()
                .or_else(|| convert_thumbnail(&entry.path, thumbnail_px));
        if let Some(pixbuf) = loaded {
            let mut cache = state.thumbnail_cache.borrow_mut();
            if cache.len() >= 512 {
                cache.clear();
            }
            cache.insert(
                entry.path.clone(),
                (entry.modified, thumbnail_px, pixbuf.clone()),
            );
            return pixbuf;
        }
    }
    let name = icon_name_for(entry);
    let theme = &state.icon_theme;
    load_theme_icon(theme, name, icon_px)
        .or_else(|| load_theme_icon(theme, "text-x-generic", icon_px))
        .or_else(|| load_theme_icon(theme, "folder", icon_px))
        .unwrap_or_else(|| blank_pixbuf(icon_px))
}

/// Small icon for the detailed list view, so rows are not 64px tall.
fn load_list_icon(state: &AppState, entry: &FileEntry, size: i32) -> gdk_pixbuf::Pixbuf {
    let name = icon_name_for(entry);
    let theme = &state.icon_theme;
    load_theme_icon(theme, name, size)
        .or_else(|| load_theme_icon(theme, "text-x-generic", size))
        .or_else(|| load_theme_icon(theme, "folder", size))
        .unwrap_or_else(|| blank_pixbuf(size))
}

fn blank_pixbuf(size: i32) -> gdk_pixbuf::Pixbuf {
    let pixbuf = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, true, 8, size, size)
        .expect("pixbuf allocation cannot fail for small icons");
    pixbuf.fill(0xffffff00);
    pixbuf
}

fn icon_name_for(entry: &FileEntry) -> &'static str {
    if entry.kind == EntryKind::Symlink && entry.is_directory {
        return "folder-symbolic";
    }
    if entry.kind == EntryKind::Symlink {
        return "emblem-symbolic-link";
    }
    if entry.is_directory {
        return "folder";
    }
    let extension = entry
        .path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" | "tif" | "tiff" | "ico"
        | "heic" | "heif" | "heics" | "heifs" | "avif" | "avifs" => "image-x-generic",
        "mp3" | "flac" | "ogg" | "wav" | "m4a" | "opus" | "aac" => "audio-x-generic",
        "mp4" | "mkv" | "avi" | "webm" | "mov" | "mpg" | "mpeg" => "video-x-generic",
        "pdf" => "application-pdf",
        "zip" | "tar" | "gz" | "xz" | "bz2" | "7z" | "rar" | "zst" => "package-x-generic",
        "txt" | "md" | "log" | "ini" | "conf" | "cfg" => "text-x-generic",
        "rs" | "c" | "h" | "cpp" | "py" | "js" | "ts" | "sh" | "html" | "css" | "json" | "toml"
        | "yaml" | "yml" => "text-x-generic",
        "deb" | "rpm" | "pkg" | "appimage" => "application-x-executable",
        _ => "text-x-generic",
    }
}

fn is_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "bmp"
            | "webp"
            | "svg"
            | "tif"
            | "tiff"
            | "ico"
            | "heic"
            | "heif"
            | "heics"
            | "heifs"
            | "avif"
            | "avifs"
    )
}

/// Folders inside the pictures directory, and folders made up mostly of
/// images, are shown as thumbnails by default.
fn folder_prefers_thumbnails(dir: &Path) -> bool {
    let pictures = std::env::var_os("XDG_PICTURES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join("Pictures"));
    if dir == pictures || dir.starts_with(&pictures) {
        return true;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut files = 0usize;
    let mut images = 0usize;
    for entry in entries.flatten().take(200) {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        files += 1;
        if is_image(&entry.path()) {
            images += 1;
        }
    }
    images >= 2 && images * 2 >= files
}

fn type_description(entry: &FileEntry) -> String {
    match entry.kind {
        EntryKind::Directory => "Folder".to_owned(),
        EntryKind::Symlink if entry.is_directory => "Link to folder".to_owned(),
        EntryKind::Symlink => "Link".to_owned(),
        EntryKind::Other => "Special file".to_owned(),
        EntryKind::File => entry
            .path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| format!("{} file", extension.to_ascii_uppercase()))
            .unwrap_or_else(|| "File".to_owned()),
    }
}

/// Human-readable size with the exact byte count appended, for the
/// Properties dialog (e.g. `1.5 KiB (1536 bytes)`).
fn format_size_detailed(size: u64) -> String {
    if size < 1024 {
        format!("{size} B")
    } else {
        format!("{} ({size} bytes)", format_size(size))
    }
}

/// Total size and item count of a folder tree. Symlinks are counted by their
/// own length and never followed, so a linked folder cannot inflate (or loop)
/// the total. Unreadable entries are skipped rather than failing the walk.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct FolderSize {
    bytes: u64,
    items: u64,
}

/// Bytes a transfer of `path` will move: recursive total for folders,
/// own length for files and symlinks.
fn transfer_source_bytes(path: &Path) -> u64 {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => folder_size(path).bytes,
        Ok(metadata) => metadata.len(),
        Err(_) => 0,
    }
}

fn folder_size(root: &Path) -> FolderSize {
    let mut total = FolderSize::default();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            total.items = total.items.saturating_add(1);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() => stack.push(path),
                Ok(metadata) => {
                    total.bytes = total.bytes.saturating_add(metadata.len());
                }
                Err(_) => {}
            }
        }
    }
    total
}

/// Clipboard text for `paths`: plain paths for pasting into a terminal or
/// editor, or `file://` URIs (the form internal Copy already used).
fn copy_path_text(paths: &[PathBuf], as_uri: bool) -> String {
    if as_uri {
        paths
            .iter()
            .map(|path| bookmarks::path_to_uri(path))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        paths
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn format_size(size: u64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = size as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{size} B")
    } else {
        format!("{value:.1} {}", units[unit])
    }
}

/// Disk space is shown in decimal gigabytes.
fn format_gb(size: u64) -> String {
    format!("{:.1} GB", size as f64 / 1_000_000_000.0)
}

/// Return `(free, total)` bytes for the filesystem containing `path`.
/// `(free, total)` when `path` is exactly a mount root (drive, phone,
/// filesystem root), so Properties can report volume usage instead of a
/// recursive folder walk.
fn mount_filesystem_info(path: &Path) -> Option<(u64, u64)> {
    let monitor = gio::VolumeMonitor::get();
    let is_root = monitor
        .mounts()
        .iter()
        .any(|mount| mount.root().path().as_deref() == Some(path));
    if is_root {
        disk_space(path)
    } else {
        None
    }
}

fn disk_space(path: &Path) -> Option<(u64, u64)> {
    let file = gtk::gio::File::for_path(path);
    let info = file
        .query_filesystem_info(
            "filesystem::size,filesystem::free",
            gtk::gio::Cancellable::NONE,
        )
        .ok()?;
    let total = info.attribute_uint64("filesystem::size");
    let free = info.attribute_uint64("filesystem::free");
    if total == 0 {
        return None;
    }
    Some((free, total))
}

fn format_time(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs() as i64);
    let Some(seconds) = seconds else {
        return "—".to_owned();
    };
    match glib::DateTime::from_unix_local(seconds) {
        Ok(date) => date
            .format("%Y-%m-%d %H:%M")
            .map(|value| value.to_string())
            .unwrap_or_else(|_| "—".into()),
        Err(_) => "—".to_owned(),
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn window_default_path(config: &AppConfig) -> PathBuf {
    config
        .get("last_folder")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .unwrap_or_else(home_dir)
}

fn resolve_path(path: &Path) -> PathBuf {
    let path = expand_tilde(path);
    if path.is_absolute() {
        path
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    }
}

fn resolve_path_for(current: &Path, path: &Path) -> PathBuf {
    let path = expand_tilde(path);
    if path.is_absolute() {
        path
    } else if path == Path::new("~") {
        home_dir()
    } else {
        current.join(path)
    }
}

fn expand_tilde(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text == "~" {
        home_dir()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        path.to_path_buf()
    }
}

fn parse_wallpaper_mode(mode: &str) -> crate::config::WallpaperMode {
    match mode {
        "color" => crate::config::WallpaperMode::Color,
        "stretch" => crate::config::WallpaperMode::Stretch,
        "fit" => crate::config::WallpaperMode::Fit,
        "center" => crate::config::WallpaperMode::Center,
        "tile" => crate::config::WallpaperMode::Tile,
        "crop" => crate::config::WallpaperMode::Crop,
        "screen" => crate::config::WallpaperMode::Screen,
        _ => crate::config::WallpaperMode::Fill,
    }
}

fn set_clipboard_text(text: &str) {
    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    clipboard.set_text(text);
}

fn set_clipboard_paths(window: &ApplicationWindow, paths: &[PathBuf]) {
    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    let text = paths
        .iter()
        .map(|path| bookmarks::path_to_uri(path))
        .collect::<Vec<_>>()
        .join("\n");
    clipboard.set_text(&text);
    let _ = window;
}

fn launch_path(parent: Option<&ApplicationWindow>, path: &Path) {
    let uri = bookmarks::path_to_uri(path);
    if let Err(error) = gtk::show_uri_on_window(parent, &uri, gtk::current_event_time()) {
        show_error(parent, &format!("Cannot open {}: {error}", path.display()));
    }
}

fn show_error(parent: Option<&ApplicationWindow>, message: &str) {
    let dialog = MessageDialog::new(
        parent,
        DialogFlags::MODAL,
        MessageType::Error,
        gtk::ButtonsType::Close,
        message,
    );
    dialog.set_title("PCManFM Rs");
    dialog.run();
    dialog.close();
}

fn confirm_dialog(parent: &ApplicationWindow, message: &str) -> bool {
    let dialog = MessageDialog::new(
        Some(parent),
        DialogFlags::MODAL,
        MessageType::Question,
        gtk::ButtonsType::Cancel,
        message,
    );
    dialog.set_title("PCManFM Rs");
    dialog.add_button("Continue", ResponseType::Ok);
    dialog.set_default_response(ResponseType::Ok);
    let response = dialog.run();
    dialog.close();
    response == ResponseType::Ok
}

/// Ask whether existing destination names may be replaced. Returns `Skip`
/// when the non-conflicting transfers should still proceed, and `Cancel` when
/// the whole drop should be abandoned.
fn ask_replace_conflicts(parent: &ApplicationWindow, conflicts: &[PathBuf]) -> ConflictChoice {
    let names = conflict_names(conflicts);
    let shown = names.iter().take(8).cloned().collect::<Vec<_>>().join("\n");
    let remaining = names.len().saturating_sub(8);
    let count = conflicts.len();
    let mut message = if count == 1 {
        format!("“{}” already exists in this folder.\n\nReplace it?", shown)
    } else {
        format!("{count} items already exist in this folder:\n\n{shown}")
    };
    if remaining > 0 {
        message.push_str(&format!("\n…and {remaining} more"));
    }
    if count > 1 {
        message.push_str("\n\nReplace them?");
    }

    let dialog = MessageDialog::new(
        Some(parent),
        DialogFlags::MODAL,
        MessageType::Question,
        gtk::ButtonsType::None,
        message.as_str(),
    );
    dialog.set_title("Replace existing items?");
    dialog.add_button("Cancel", ResponseType::Cancel);
    dialog.add_button("Skip", ResponseType::No);
    dialog.add_button("Replace", ResponseType::Yes);
    // Default to the non-destructive choice.
    dialog.set_default_response(ResponseType::Cancel);
    let response = dialog.run();
    dialog.close();
    match response {
        ResponseType::Yes => ConflictChoice::Replace,
        ResponseType::No => ConflictChoice::Skip,
        _ => ConflictChoice::Cancel,
    }
}

fn conflict_names(conflicts: &[PathBuf]) -> Vec<String> {
    let mut names: Vec<String> = conflicts
        .iter()
        .map(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
                .replace(|c: char| c.is_control(), " ")
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

fn ask_text(
    parent: &ApplicationWindow,
    title: &str,
    prompt: &str,
    initial: &str,
) -> Option<String> {
    let dialog = gtk::Dialog::with_buttons(
        Some(title),
        Some(parent),
        DialogFlags::MODAL,
        &[("Cancel", ResponseType::Cancel), ("OK", ResponseType::Ok)],
    );
    dialog.set_default_size(360, 100);
    let content = dialog.content_area();
    let label = Label::new(Some(prompt));
    label.set_halign(Align::Start);
    let entry = Entry::new();
    entry.set_text(initial);
    entry.set_activates_default(true);
    entry.select_region(0, -1);
    content.add(&label);
    content.add(&entry);
    dialog.show_all();
    dialog.set_default_response(ResponseType::Ok);
    let response = dialog.run();
    let text = entry.text().to_string();
    dialog.close();
    if response == ResponseType::Ok {
        Some(text)
    } else {
        None
    }
}

fn show_about(parent: &ApplicationWindow) {
    let dialog = gtk::Dialog::with_buttons(
        Some("About"),
        Some(parent),
        DialogFlags::MODAL,
        &[("Close", ResponseType::Close)],
    );
    dialog.set_default_size(440, 360);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin(16);

    let title = Label::new(None);
    title.set_markup("<span size=\"x-large\" weight=\"bold\">PCManFM Rs</span>");
    title.set_halign(Align::Start);
    content.pack_start(&title, false, false, 0);

    let version = Label::new(Some(&format!(
        "Version {} — {}",
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_DESCRIPTION")
    )));
    version.set_halign(Align::Start);
    version.set_line_wrap(true);
    version.set_width_chars(56);
    version.style_context().add_class("dim-label");
    content.pack_start(&version, false, false, 0);

    content.pack_start(
        &gtk::Separator::new(Orientation::Horizontal),
        false,
        false,
        0,
    );

    let credits = Label::new(Some("Credits: kafudz"));
    credits.set_halign(Align::Start);
    credits.set_line_wrap(true);
    credits.set_width_chars(56);
    credits.set_selectable(true);
    content.pack_start(&credits, false, false, 0);

    let license = Label::new(Some(&format!(
        "License: {}\n\nThis program is free software; you can redistribute it and/or modify it \
         under the terms of the GNU General Public License as published by the Free Software \
         Foundation; either version 2 of the License, or (at your option) any later version.",
        env!("CARGO_PKG_LICENSE")
    )));
    license.set_halign(Align::Start);
    license.set_line_wrap(true);
    license.set_width_chars(56);
    license.set_selectable(true);
    license.style_context().add_class("dim-label");
    content.pack_start(&license, false, false, 0);

    dialog.connect_response(|dialog, _| dialog.close());
    dialog.show_all();
}

fn add_property_row(content: &gtk::Box, text: &str) -> Label {
    let label = Label::new(Some(text));
    label.set_halign(Align::Start);
    label.set_selectable(true);
    content.add(&label);
    label
}

fn show_properties(parent: &ApplicationWindow, path: &Path) {
    let metadata = fs::symlink_metadata(path);

    let dialog = gtk::Dialog::with_buttons(
        Some("Properties"),
        Some(parent),
        DialogFlags::MODAL,
        &[("Close", ResponseType::Close)],
    );
    dialog.set_default_size(420, 160);
    let content = dialog.content_area();
    content.set_spacing(10);
    content.set_margin(12);

    match &metadata {
        Err(error) => {
            add_property_row(&content, &format!("Cannot read properties: {error}"));
        }
        Ok(metadata) => {
            let kind = if metadata.is_dir() {
                "Folder"
            } else if metadata.file_type().is_symlink() {
                "Symbolic link"
            } else {
                "File"
            };
            let modified = metadata
                .modified()
                .map(format_time)
                .unwrap_or_else(|_| "—".into());
            let readonly = if metadata.permissions().readonly() {
                "yes"
            } else {
                "no"
            };
            add_property_row(
                &content,
                &format!(
                    "Name: {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ),
            );
            add_property_row(
                &content,
                &format!(
                    "Location: {}",
                    path.parent()
                        .map(|parent| parent.display().to_string())
                        .unwrap_or_default()
                ),
            );
            add_property_row(&content, &format!("Type: {kind}"));

            if metadata.is_dir() {
                if let Some((free, total)) = mount_filesystem_info(path) {
                    // A mount root (drive/phone): report the filesystem
                    // instead of walking the whole volume.
                    add_property_row(&content, &format!("Size: {}", format_size_detailed(total)));
                    add_property_row(&content, &format!("Free: {}", format_size_detailed(free)));
                } else {
                    // Folder totals can be slow on big trees, so walk on a worker
                    // thread and fill the rows in when the result arrives.
                    let size_label = add_property_row(&content, "Size: Calculating…");
                    let items_label = add_property_row(&content, "Items: Calculating…");
                    let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
                    receiver.attach(None, move |total: FolderSize| {
                        size_label
                            .set_text(&format!("Size: {}", format_size_detailed(total.bytes)));
                        items_label.set_text(&format!("Items: {}", total.items));
                        glib::ControlFlow::Break
                    });
                    let target = path.to_path_buf();
                    thread::spawn(move || {
                        let _ = sender.send(folder_size(&target));
                    });
                }
            } else {
                add_property_row(
                    &content,
                    &format!("Size: {}", format_size_detailed(metadata.len())),
                );
            }
            add_property_row(&content, &format!("Modified: {modified}"));
            add_property_row(&content, &format!("Read-only: {readonly}"));
        }
    }

    if let Ok(metadata) = &metadata {
        // Scripts and AppImages usually need the executable bit before the
        // desktop can launch them. Offer the toggle only where it matters.
        if is_executable_candidate(path, metadata) {
            let checkbox = gtk::CheckButton::with_label("Allow executing file as program");
            checkbox.set_active(is_executable(metadata));
            let target = path.to_path_buf();
            let error_parent = parent.clone();
            // Reverting a failed toggle flips the button again; guard against
            // re-entering the handler while we do that.
            let updating = Rc::new(Cell::new(false));
            checkbox.connect_toggled(move |button| {
                if updating.get() {
                    return;
                }
                if let Err(error) = set_executable(&target, button.is_active()) {
                    updating.set(true);
                    button.set_active(!button.is_active());
                    updating.set(false);
                    show_error(
                        Some(&error_parent),
                        &format!(
                            "Cannot change the executable permission for {}: {error}",
                            target.display()
                        ),
                    );
                }
            });
            content.add(&checkbox);

            let hint = Label::new(Some(
                "Sets the executable bit for scripts and AppImages. The change is applied immediately.",
            ));
            hint.set_halign(Align::Start);
            hint.set_line_wrap(true);
            hint.style_context().add_class("dim-label");
            content.add(&hint);
        }
    }

    dialog.show_all();
    dialog.run();
    dialog.close();
}

fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

fn set_executable(path: &Path, executable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)?.permissions().mode();
    let mode = if executable {
        mode | 0o111
    } else {
        mode & !0o111
    };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// Whether the Properties dialog should offer the executable-bit toggle.
/// Shell scripts and AppImages are the common case, including files whose
/// extension does not advertise their type.
fn is_executable_candidate(path: &Path, metadata: &fs::Metadata) -> bool {
    if !metadata.is_file() {
        return false;
    }

    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    const SCRIPT_EXTENSIONS: &[&str] = &[
        ".sh", ".bash", ".zsh", ".fish", ".ksh", ".csh", ".run", ".bin",
    ];
    if name.ends_with(".appimage")
        || SCRIPT_EXTENSIONS
            .iter()
            .any(|extension| name.ends_with(extension))
    {
        return true;
    }

    // Shebang scripts and ELF binaries (AppImages are ELF files even when the
    // name has no extension) still deserve the toggle.
    use std::io::Read;
    let mut header = [0u8; 4];
    let read = fs::File::open(path)
        .and_then(|mut file| file.read(&mut header))
        .unwrap_or(0);
    (read >= 2 && &header[..2] == b"#!") || (read >= 4 && &header[..4] == b"\x7fELF")
}

fn show_preferences_dialog(state: &AppState, parent: Option<&ApplicationWindow>) {
    let fallback = state.last_window().map(|window| window.window.clone());
    let parent = parent.or(fallback.as_ref());
    let dialog = gtk::Dialog::with_buttons(
        Some("Preferences"),
        parent,
        DialogFlags::MODAL,
        &[("Close", ResponseType::Close)],
    );
    dialog.set_default_size(440, 460);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin(12);

    let config = state.config.borrow();
    let hidden = gtk::CheckButton::with_label("Show hidden files");
    hidden.set_active(
        state
            .last_window()
            .and_then(|window| window.active_page())
            .map(|page| page.hidden.get())
            .unwrap_or(false),
    );
    let use_trash = gtk::CheckButton::with_label("Move deleted files to Trash");
    use_trash.set_active(config.use_trash);
    let confirm_delete = gtk::CheckButton::with_label("Ask before deleting");
    confirm_delete.set_active(config.confirm_delete);
    let single_click = gtk::CheckButton::with_label("Open items with a single click");
    single_click.set_active(config.single_click);
    let show_sidebar = gtk::CheckButton::with_label("Show side pane");
    show_sidebar.set_active(config.show_side_pane);
    let show_toolbar = gtk::CheckButton::with_label("Show toolbar buttons");
    show_toolbar.set_active(config.show_toolbar);
    let show_location = gtk::CheckButton::with_label("Show location bar");
    show_location.set_active(config.show_location_bar);
    let show_status = gtk::CheckButton::with_label("Show status bar");
    show_status.set_active(config.show_statusbar);
    let show_tabs = gtk::CheckButton::with_label("Always show tab bar");
    show_tabs.set_active(config.show_tabs);
    for button in [
        &hidden,
        &use_trash,
        &confirm_delete,
        &single_click,
        &show_sidebar,
        &show_toolbar,
        &show_location,
        &show_status,
        &show_tabs,
    ] {
        content.add(button);
    }
    // View mode: default for new tabs and applied to open pages on Close.
    content.add(&gtk::Separator::new(Orientation::Horizontal));
    let view_heading = Label::new(Some("View Mode"));
    view_heading.set_halign(Align::Start);
    view_heading.style_context().add_class("dim-label");
    content.add(&view_heading);
    let current_mode = state
        .last_window()
        .and_then(|window| window.active_page())
        .map(|page| page.view_mode.get())
        .unwrap_or(config.view_mode);
    let mut view_radios: Vec<gtk::RadioButton> = Vec::new();
    let mut view_group: Option<gtk::RadioButton> = None;
    for (label, mode) in [
        ("Icon View", ViewMode::Icon),
        ("Compact View", ViewMode::Compact),
        ("Detailed List", ViewMode::Detailed),
        ("Thumbnails", ViewMode::Thumbnail),
    ] {
        let radio = match &view_group {
            Some(group) => gtk::RadioButton::with_label_from_widget(group, label),
            None => gtk::RadioButton::with_label(label),
        };
        if view_group.is_none() {
            view_group = Some(radio.clone());
        }
        radio.set_active(current_mode == mode);
        content.add(&radio);
        view_radios.push(radio);
    }
    let selected_view_mode = move |radios: &[gtk::RadioButton]| {
        for (radio, mode) in radios.iter().zip([
            ViewMode::Icon,
            ViewMode::Compact,
            ViewMode::Detailed,
            ViewMode::Thumbnail,
        ]) {
            if radio.is_active() {
                return mode;
            }
        }
        ViewMode::Icon
    };

    // Sort order for open pages.
    let current_sort = state
        .last_window()
        .and_then(|window| window.active_page())
        .map(|page| page.sort.get())
        .unwrap_or(config.sort);
    let sort_row = gtk::Box::new(Orientation::Horizontal, 8);
    let sort_label = Label::new(Some("Sort by:"));
    sort_label.set_halign(Align::Start);
    let sort_combo = gtk::ComboBoxText::new();
    for label in ["Name", "Type", "Size", "Modified"] {
        sort_combo.append_text(label);
    }
    sort_combo.set_active(Some(match current_sort.field {
        SortField::Name => 0,
        SortField::Type => 1,
        SortField::Size => 2,
        SortField::Modified => 3,
    }));
    let ascending = gtk::CheckButton::with_label("Ascending");
    ascending.set_active(current_sort.ascending);
    sort_row.pack_start(&sort_label, false, false, 0);
    sort_row.pack_start(&sort_combo, false, false, 0);
    sort_row.pack_start(&ascending, false, false, 0);
    content.add(&sort_row);
    content.add(&gtk::Separator::new(Orientation::Horizontal));

    let terminal_row = gtk::Box::new(Orientation::Horizontal, 8);
    let terminal_label = Label::new(Some("Terminal:"));
    let terminal_entry = Entry::new();
    terminal_entry.set_text(&config.terminal_command);
    terminal_entry.set_placeholder_text(Some("Auto-detect (e.g. st-rust)"));
    terminal_entry.set_hexpand(true);
    terminal_row.pack_start(&terminal_label, false, false, 0);
    terminal_row.pack_start(&terminal_entry, true, true, 0);
    content.add(&terminal_row);

    let note = Label::new(Some(
        "These preferences are stored in the current PCManFM profile.",
    ));
    note.set_line_wrap(true);
    note.set_halign(Align::Start);
    note.style_context().add_class("dim-label");
    content.add(&note);
    drop(config);

    dialog.show_all();
    dialog.run();
    let mut config = state.config.borrow_mut();
    config.use_trash = use_trash.is_active();
    config.confirm_delete = confirm_delete.is_active();
    config.single_click = single_click.is_active();
    config.show_side_pane = show_sidebar.is_active();
    config.show_toolbar = show_toolbar.is_active();
    config.show_location_bar = show_location.is_active();
    config.show_statusbar = show_status.is_active();
    config.show_tabs = show_tabs.is_active();
    config.terminal_command = terminal_entry.text().trim().to_owned();
    let view_mode = selected_view_mode(&view_radios);
    config.view_mode = view_mode;
    let sort_field = match sort_combo.active().unwrap_or(0) {
        1 => SortField::Type,
        2 => SortField::Size,
        3 => SortField::Modified,
        _ => SortField::Name,
    };
    let new_sort = SortOptions {
        field: sort_field,
        ascending: ascending.is_active(),
        directories_first: config.sort.directories_first,
    };
    config.sort = new_sort;
    drop(config);
    dialog.close();
    state.save_config();

    for window in state.windows.borrow().iter() {
        window.apply_config_visibility();
        for page in window.pages.borrow().iter().cloned().collect::<Vec<_>>() {
            page.set_hidden(hidden.is_active());
            page.set_sort(new_sort);
            page.set_view_mode(view_mode);
        }
    }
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
    use super::*;

    #[test]
    fn recognizes_webp_heif_and_tiff_images() {
        for name in [
            "a.webp", "a.WEBP", "a.heic", "a.heif", "a.avif", "a.tif", "a.tiff", "a.png",
        ] {
            assert!(is_image(Path::new(name)), "{name} should be an image");
        }
        assert!(!is_image(Path::new("a.txt")));
        assert!(!is_image(Path::new("a.rar")));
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
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1536), "1.5 KiB");
        assert_eq!(format_size(1024 * 1024), "1.0 MiB");
        assert_eq!(format_size(395_821_907_968), "368.6 GiB");
        assert_eq!(format_gb(395_821_907_968), "395.8 GB");
    }

    #[test]
    fn folder_size_sums_files_recursively() {
        let dir = temp_dir("folder-size");
        fs::write(dir.join("a.txt"), b"12345").unwrap();
        let sub = dir.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("b.bin"), b"123").unwrap();

        let total = folder_size(&dir);
        assert_eq!(total.bytes, 8);
        assert_eq!(total.items, 3);

        // A symlink back to the folder itself must not be followed.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&dir, dir.join("loop")).unwrap();
            let total = folder_size(&dir);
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
        assert_eq!(copy_path_text(&paths, false), "/tmp/a b.txt\n/tmp/c.txt");
        assert_eq!(
            copy_path_text(&paths, true),
            "file:///tmp/a%20b.txt\nfile:///tmp/c.txt"
        );
        assert_eq!(format_size_detailed(500), "500 B");
        assert_eq!(format_size_detailed(1536), "1.5 KiB (1536 bytes)");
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

        let transfers = plan_drop(&destination, vec![source.clone()], false).unwrap();
        assert_eq!(transfers.len(), 1);
        assert_eq!(transfers[0].target, destination.join("file.txt"));
        assert!(!transfers[0].exists);
        assert!(!transfers[0].replace);

        fs::write(destination.join("file.txt"), b"old").unwrap();
        let transfers = plan_drop(&destination, vec![source], false).unwrap();
        assert!(transfers[0].exists);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plan_drop_skips_same_folder_and_duplicate_sources() {
        let dir = temp_dir("drop-skip");
        let source = dir.join("file.txt");
        fs::write(&source, b"payload").unwrap();

        let transfers = plan_drop(&dir, vec![source.clone(), source], true).unwrap();
        assert!(transfers.is_empty());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cross_device_detects_different_filesystems() {
        let dir = temp_dir("cross-device");
        let file = dir.join("a.txt");
        fs::write(&file, b"x").unwrap();
        assert!(!cross_device(&file, &dir));
        // /dev is a different device than any regular temp directory.
        assert!(cross_device(&file, Path::new("/dev")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plan_drop_rejects_moving_folder_into_itself() {
        let dir = temp_dir("drop-nested");
        let source = dir.join("source");
        let nested = source.join("nested");
        fs::create_dir_all(&nested).unwrap();

        let error = plan_drop(&nested, vec![source], false).unwrap_err();
        assert!(error.contains("into itself"));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detects_executable_candidates() {
        let dir = temp_dir("exec-candidate");

        let script = dir.join("run.sh");
        fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
        assert!(is_executable_candidate(
            &script,
            &fs::metadata(&script).unwrap()
        ));

        let shebang = dir.join("tool");
        fs::write(&shebang, b"#!/usr/bin/env python3\n").unwrap();
        assert!(is_executable_candidate(
            &shebang,
            &fs::metadata(&shebang).unwrap()
        ));

        let appimage = dir.join("Tool.AppImage");
        fs::write(&appimage, b"not really an appimage").unwrap();
        assert!(is_executable_candidate(
            &appimage,
            &fs::metadata(&appimage).unwrap()
        ));

        let plain = dir.join("notes.txt");
        fs::write(&plain, b"just text").unwrap();
        assert!(!is_executable_candidate(
            &plain,
            &fs::metadata(&plain).unwrap()
        ));

        assert!(!is_executable_candidate(&dir, &fs::metadata(&dir).unwrap()));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn set_executable_toggles_execute_bits() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("exec-mode");
        let script = dir.join("run.sh");
        fs::write(&script, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_executable(&fs::metadata(&script).unwrap()));

        set_executable(&script, true).unwrap();
        let mode = fs::metadata(&script).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);

        set_executable(&script, false).unwrap();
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
