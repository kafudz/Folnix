//! Sidebar: places, bookmarks, volumes, mount handling, drag-to-sidebar.

use super::*;
use crate::i18n::translate as tr;

impl MainWindow {
    pub(super) fn setup_sidebar_drop(&self) {
        // Request the drop data ourselves and call drag_finish exactly once in
        // drag-data-received. Including DestDefaults::DROP would make GTK call
        // drag_finish a second time after our handler, which double-frees the
        // drag context and crashes the process.
        self.sidebar.drag_dest_set(
            DestDefaults::MOTION | DestDefaults::HIGHLIGHT,
            &crate::dnd::drop_targets(),
            gdk::DragAction::MOVE | gdk::DragAction::COPY,
        );

        self.sidebar
            .connect_drag_drop(move |view, context, x, y, time| {
                match view.drag_dest_find_target(context, None) {
                    Some(target) if target.name() == crate::dnd::XDS_TARGET => {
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
                            crate::dnd::xds_prepare(&context.source_window(), &dest).then_some(())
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
        self.sidebar
            .connect_drag_motion(move |view, context, x, y, time| {
                let action = if state.internal_drag.get() {
                    gdk::DragAction::MOVE
                } else {
                    gdk::DragAction::COPY
                };
                context.drag_status(action, time);
                // Mark the place under the pointer as the drop target.
                if let Some((Some(tree_path), _, _, _)) = view.path_at_pos(x, y) {
                    view.selection().select_path(&tree_path);
                }
                true
            });

        let this = self.clone();
        self.sidebar.connect_drag_leave(move |_, _, _| {
            this.sync_sidebar_selection();
        });

        let this = self.clone();
        self.sidebar
            .connect_drag_data_received(move |view, context, x, y, data, info, time| {
                // Drop is over; restore the place that matches the open folder.
                this.sync_sidebar_selection();
                if info == crate::dnd::XDS_INFO {
                    match data.data().first().copied() {
                        Some(b'S') => {
                            if let Some(page) = this.active_page() {
                                page.reload();
                            }
                        }
                        Some(b'F') => crate::dnd::xds_clear_target(&context.source_window()),
                        _ => {}
                    }
                    context.drag_finish(true, false, time);
                    return;
                }
                if info != crate::dnd::URI_INFO {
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

    pub(super) fn rebuild_sidebar(&self) {
        self.load_sidebar();
    }

    /// (Re)build the folder-tree roots: Home and File System, collapsed.
    /// Children load lazily on expand (see `expand_tree_row`).
    pub(super) fn load_tree_roots(&self) {
        self.tree_store.clear();
        self.tree_loaded.borrow_mut().clear();
        let home = home_dir();
        self.append_tree_row(None, tr("Home"), &home, "user-home");
        self.append_tree_row(None, tr("File System"), Path::new("/"), "drive-harddisk");
    }

    fn append_tree_row(
        &self,
        parent: Option<&gtk::TreeIter>,
        label: &str,
        path: &Path,
        icon_name: &str,
    ) -> Option<gtk::TreeIter> {
        let theme = &self.state.icon_theme;
        let icon = load_sidebar_icon(theme, icon_name, SIDEBAR_ICON_PX)
            .or_else(|| load_theme_icon(theme, icon_name, SIDEBAR_ICON_PX))
            .or_else(|| load_sidebar_icon(theme, "folder", SIDEBAR_ICON_PX))
            .or_else(|| load_theme_icon(theme, "folder", SIDEBAR_ICON_PX))
            .unwrap_or_else(|| blank_pixbuf(SIDEBAR_ICON_PX));
        let uri = bookmarks::path_to_uri(path);
        let iter = self.tree_store.append(parent);
        self.tree_store
            .set(&iter, &[(0, &icon), (1, &label), (2, &uri)]);
        Some(iter)
    }

    pub(super) fn tree_row_path(&self, iter: &gtk::TreeIter) -> Option<PathBuf> {
        let uri = self.tree_store.value(iter, 2).get::<String>().ok()?;
        bookmarks::uri_to_path(&uri)
    }

    /// Load a tree row's directory children once (sorted by name,
    /// directories first to match the file view's default sort).
    /// Hidden entries are skipped, matching the places sidebar.
    pub(super) fn expand_tree_row(&self, iter: &gtk::TreeIter) {
        let Some(path) = self.tree_row_path(iter) else {
            return;
        };
        if !self.tree_loaded.borrow_mut().insert(path.clone()) {
            return;
        }
        let Ok(read_dir) = fs::read_dir(&path) else {
            return;
        };
        let mut children: Vec<(String, PathBuf, bool, &'static str)> = Vec::new();
        for entry in read_dir.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let child = entry.path();
            let is_dir = entry
                .file_type()
                .map(|t| t.is_dir() || child.is_dir())
                .unwrap_or(false);
            let icon = if is_dir { "folder" } else { "text-x-generic" };
            children.push((name.to_string_lossy().into_owned(), child, is_dir, icon));
        }
        children.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
        });
        for (name, child, _is_dir, icon) in &children {
            let _ = self.append_tree_row(Some(iter), name, child, icon);
        }
    }

    /// Apply the configured side-pane mode: show the tree or the
    /// places list (the search entry and box visibility are handled
    /// by apply_config_visibility).
    pub(super) fn apply_side_pane_mode(&self) {
        let tree = self.state.config.borrow().side_pane_mode == SidePaneMode::DirectoryTree;
        self.tree_view.set_visible(tree);
        self.sidebar.set_visible(!tree);
        if tree && self.tree_store.iter_first().is_none() {
            self.load_tree_roots();
        }
    }

    /// Mount a volume, then open it. VolumeMonitor signals also refresh the
    /// sidebar; rebuilding here covers backends that don't emit them.
    pub(super) fn mount_volume(&self, volume: gio::Volume) {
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
                Err(error) => crate::dialogs::show_error(
                    Some(&window),
                    &format!("Cannot mount device: {error}"),
                ),
            },
        );
    }

    /// If the active page is showing the removed mount, fall back home so the
    /// view doesn't sit on a path that no longer exists.
    pub(super) fn leave_removed_mount(&self, root: Option<PathBuf>) {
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

    pub(super) fn eject_mount(&self, mount: gio::Mount) {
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
                Err(error) => crate::dialogs::show_error(
                    Some(&window),
                    &format!("Cannot safely remove device: {error}"),
                ),
            },
        );
    }

    pub(super) fn unmount_mount(&self, mount: gio::Mount) {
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
                Err(error) => crate::dialogs::show_error(
                    Some(&window),
                    &format!("Cannot unmount device: {error}"),
                ),
            },
        );
    }

    pub(super) fn eject_volume(&self, volume: gio::Volume) {
        let this = self.clone();
        let window = self.window.clone();
        volume.eject_with_operation(
            gio::MountUnmountFlags::NONE,
            None::<&gio::MountOperation>,
            gio::Cancellable::NONE,
            move |result| match result {
                Ok(()) => this.rebuild_sidebar(),
                Err(error) => crate::dialogs::show_error(
                    Some(&window),
                    &format!("Cannot safely remove device: {error}"),
                ),
            },
        );
    }

    /// Mount an unmounted volume specifically to receive a drop: once
    /// mounted, deliver the paths to its root.
    pub(super) fn mount_volume_for_drop(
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
                Err(error) => crate::dialogs::show_error(
                    Some(&window),
                    &format!("Cannot mount device: {error}"),
                ),
            },
        );
    }

    pub(super) fn load_sidebar(&self) {
        self.sidebar_store.clear();
        // Icons are flat symbolic glyphs painted in the theme's text
        // colour; remember the colour so a theme switch can be noticed.
        set_sidebar_icon_color(widget_foreground(&self.sidebar));
        let home = home_dir();
        add_place(
            &self.sidebar_store,
            &self.state.icon_theme,
            tr("Home"),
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
            tr("File System"),
            Path::new("/"),
            "drive-harddisk",
        );
        // Computer opens the computer:// view (drives + volumes).
        add_place_uri(
            &self.sidebar_store,
            &self.state.icon_theme,
            tr("Computer"),
            COMPUTER_VIEW_PATH,
            "computer",
        );
        add_place_uri(
            &self.sidebar_store,
            &self.state.icon_theme,
            crate::i18n::translate("Applications"),
            APPLICATIONS_VIEW_PATH,
            "system-run",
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
            // Trash opens the trash:// view in the main pane.
            add_place_uri(
                &self.sidebar_store,
                &self.state.icon_theme,
                tr("Trash"),
                TRASH_VIEW_PATH,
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
                "user-bookmarks",
            );
        }
        drop(bookmarks);
        self.sync_sidebar_selection();
    }

    /// Highlight the sidebar entry matching the active folder, if any.
    pub(super) fn sync_sidebar_selection(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        let page_path = page.path.borrow().clone();
        let uri = if page_path.as_path() == Path::new(TRASH_VIEW_PATH) {
            TRASH_VIEW_PATH.to_owned()
        } else if page_path.as_path() == Path::new(COMPUTER_VIEW_PATH) {
            COMPUTER_VIEW_PATH.to_owned()
        } else if page_path.as_path() == Path::new(APPLICATIONS_VIEW_PATH) {
            APPLICATIONS_VIEW_PATH.to_owned()
        } else {
            bookmarks::path_to_uri(&page_path)
        };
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
}

pub(super) fn add_place(
    store: &ListStore,
    theme: &gtk::IconTheme,
    label: &str,
    path: &Path,
    icon_name: &str,
) {
    let uri = bookmarks::path_to_uri(path);
    add_place_uri(store, theme, label, &uri, icon_name);
}

pub(super) fn add_place_uri(
    store: &ListStore,
    theme: &gtk::IconTheme,
    label: &str,
    uri: &str,
    icon_name: &str,
) {
    let icon = load_sidebar_icon(theme, icon_name, SIDEBAR_ICON_PX)
        .or_else(|| load_theme_icon(theme, icon_name, SIDEBAR_ICON_PX))
        .or_else(|| load_sidebar_icon(theme, "folder", SIDEBAR_ICON_PX))
        .or_else(|| load_theme_icon(theme, "folder", SIDEBAR_ICON_PX))
        .unwrap_or_else(|| blank_pixbuf(SIDEBAR_ICON_PX));
    store.insert_with_values(None, &[(0, &icon), (1, &label), (2, &uri)]);
}

/// Sidebar URI prefix for unmounted volumes (they have no path yet).
pub(super) const VOLUME_URI_PREFIX: &str = "volume://";

/// Stable sidebar key for a volume, derived from its unix-device identifier
/// (falling back to its name) and URI-escaped.
pub(super) fn volume_uri(volume: &gio::Volume) -> String {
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

pub(super) fn find_volume_by_uri(uri: &str) -> Option<gio::Volume> {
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
pub(super) fn mount_is_phone(mount: &gio::Mount) -> bool {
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

pub(super) fn mount_icon_name(mount: &gio::Mount) -> String {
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

pub(super) fn volume_icon_name(volume: &gio::Volume) -> String {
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
pub(super) fn row_iter(store: &ListStore, index: usize) -> Option<gtk::TreeIter> {
    if index > i32::MAX as usize {
        return None;
    }
    store.iter_nth_child(None, index as i32)
}

pub(super) fn sidebar_contains(store: &ListStore, path: &Path) -> bool {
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
