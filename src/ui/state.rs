//! Application-wide state shared by every window.

use super::*;

#[derive(Clone, Default)]
pub(super) struct ClipboardState {
    pub(super) paths: Vec<PathBuf>,
    pub(super) cut: bool,
}

#[derive(Clone)]
#[allow(missing_debug_implementations)]
pub struct AppState {
    pub(super) app: gtk::Application,
    pub(super) config: Rc<RefCell<AppConfig>>,
    pub(super) bookmarks: Rc<RefCell<Bookmarks>>,
    pub(super) icon_theme: gtk::IconTheme,
    pub(super) clipboard: Rc<RefCell<ClipboardState>>,
    /// True while a drag started by this process is in flight, so drops between
    /// our own views move files and external drops copy them.
    pub(super) internal_drag: Rc<Cell<bool>>,
    pub(super) windows: Rc<RefCell<Vec<MainWindow>>>,
    pub(super) profile: Option<OsString>,
    pub(super) ipc_server: Rc<RefCell<Option<IpcServer>>>,
    pub(super) desktop_window: Rc<RefCell<Option<ApplicationWindow>>>,
    pub(super) thumbnail_cache: ThumbnailCache,
    pub(super) ipc_primary: bool,
}

impl AppState {
    pub(super) fn new(app: gtk::Application, options: &CliOptions) -> Self {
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

    pub(super) fn install_ipc_server(&self) -> bool {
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

    pub(super) fn open_startup(&self, options: &CliOptions) {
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
        } else if (!options.desktop || options.new_window)
            && !preference_only
            && !self.open_session()
        {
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

    pub(super) fn last_window(&self) -> Option<MainWindow> {
        self.windows.borrow().last().cloned()
    }

    /// On a plain launch, reopen the last tabs and panes if "Remember
    /// last state" is on. Returns false if there is nothing to restore.
    fn open_session(&self) -> bool {
        let session = {
            let config = self.config.borrow();
            if !config.remember_state || !self.windows.borrow().is_empty() {
                return false;
            }
            config.session()
        };
        if session.tabs[0].is_empty() {
            return false;
        }
        let window = MainWindow::new(self.clone());
        if !window.restore_session(&session) {
            window.open_path(&window_default_path(&self.config.borrow()), false);
        }
        self.windows.borrow_mut().push(window);
        true
    }

    pub(super) fn open_paths(&self, paths: Vec<PathBuf>, new_window: bool) {
        let mut directories: Vec<PathBuf> = Vec::new();
        for path in paths {
            let path = resolve_path(&path);
            if is_virtual_path(&path) {
                directories.push(path);
                continue;
            }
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

    pub(super) fn save_config(&self) {
        let config = self.config.borrow();
        if let Err(error) = config.save_profile(self.profile.as_deref()) {
            eprintln!("folnix: cannot save configuration: {error}");
        }
    }

    pub(super) fn save_window_state(&self, window: &ApplicationWindow) {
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

    pub(super) fn show_preferences(&self, parent: Option<&ApplicationWindow>) {
        show_preferences_dialog(self, parent);
    }

    pub(super) fn show_desktop(&self) {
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

    pub(super) fn close_desktop(&self) {
        if let Some(window) = self.desktop_window.borrow_mut().take() {
            window.close();
        }
    }
}
