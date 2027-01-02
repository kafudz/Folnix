//! Browser tabs: one `BrowserPage` per tab (views, scanning, drag-and-drop).

use super::*;

/// Virtual-place constants/helpers shared with the sidebar.
pub(super) use navigation::{
    is_listing_path, is_virtual_path, trash_view_entries, APPLICATIONS_VIEW_PATH,
    COMPUTER_VIEW_PATH, TRASH_VIEW_PATH,
};

/// Start the application described by a `.desktop` file.
fn launch_application(window: &ApplicationWindow, path: &Path) {
    use gtk::gio::prelude::AppInfoExt;
    let result = match gtk::gio::DesktopAppInfo::from_filename(path) {
        Some(app) => app
            .launch(&[], gtk::gio::AppLaunchContext::NONE)
            .map_err(|error| error.to_string()),
        None => Err("not a launchable application".to_owned()),
    };
    if let Err(error) = result {
        crate::dialogs::show_error(
            Some(window),
            &format!("Cannot start {}: {error}", path.display()),
        );
    }
}

mod actions_menu;
mod dnd;
mod fileops;
mod hover;
mod navigation;
mod thumbnails;
mod view;
mod watching;

#[derive(Clone)]
pub(crate) struct DropHover {
    pub(super) is_icon_view: bool,
    pub(super) tree_path: TreePath,
}

#[derive(Clone)]
#[allow(missing_debug_implementations)] // GTK widgets are not Debug; same pattern as MainWindow/Pane
pub struct BrowserPage {
    pub(super) state: AppState,
    pub(super) window: ApplicationWindow,
    pub(super) root: GtkBox,
    pub(super) stack: Stack,
    pub(super) icon_view: IconView,
    pub(super) icon_store: ListStore,
    pub(super) list_view: TreeView,
    pub(super) list_columns: Vec<TreeViewColumn>,
    pub(super) list_store: ListStore,
    pub(super) location: Entry,
    pub(super) path: Rc<RefCell<PathBuf>>,
    pub(super) history: Rc<RefCell<Vec<PathBuf>>>,
    pub(super) history_index: Rc<Cell<usize>>,
    pub(super) hidden: Rc<Cell<bool>>,
    pub(super) sort: Rc<Cell<SortOptions>>,
    pub(super) view_mode: Rc<Cell<ViewMode>>,
    pub(super) view_mode_explicit: Rc<Cell<bool>>,
    pub(super) auto_thumbnail: Rc<Cell<bool>>,
    pub(super) zoom: Rc<Cell<i32>>,
    pub(super) cancel: Rc<RefCell<Option<ScanCancellation>>>,
    pub(super) generation: Rc<Cell<u64>>,
    pub(super) entries: Rc<RefCell<Vec<FileEntry>>>,
    pub(super) entry_index: Rc<RefCell<HashMap<PathBuf, usize>>>,
    pub(super) populate_index: Rc<Cell<usize>>,
    pub(super) drag_armed: Rc<Cell<bool>>,
    pub(super) drag_payload: Rc<RefCell<Vec<PathBuf>>>,
    pub(super) drag_hover: Rc<RefCell<Option<DropHover>>>,
    /// The grid's picture renderer, sized to the view's thumbnail size.
    pub(super) picture: CellRendererPixbuf,
    pub(super) shown_thumbnails: Rc<RefCell<thumbnails::Shown>>,
    /// Thumbnails already queued (or that failed).
    pub(super) thumbnail_requested: Rc<RefCell<thumbnails::Requested>>,
    /// Bumped when the view is refilled, to skip obsolete jobs.
    thumbnail_epoch: std::sync::Arc<std::sync::atomic::AtomicU64>,
    thumbnail_sender: Rc<RefCell<Option<async_channel::Sender<thumbnails::Done>>>>,
    pub(super) dir_monitor: Rc<RefCell<Option<gio::FileMonitor>>>,
    pub(super) reload_pending: Rc<Cell<bool>>,
    pub(super) monitor_batch: Rc<RefCell<Vec<PathBuf>>>,
    pub(super) monitor_full: Rc<Cell<bool>>,
    pub(super) search_mode: Rc<Cell<bool>>,
    pub(super) search_pattern: Rc<RefCell<Option<String>>>,
    pub(super) status_text: Rc<RefCell<String>>,
    pub(super) status_extra: Rc<RefCell<Option<String>>>,
    pub(super) is_active: Rc<Cell<bool>>,
    pub(super) status: Label,
    pub(super) disk_status: Label,
    pub(super) disk_bar: gtk::LevelBar,
    pub(super) transfer_bar: gtk::ProgressBar,
    pub(super) transfer_card: GtkBox,
    pub(super) transfer_cancel: Rc<RefCell<Option<crate::scheduler::CancellationToken>>>,
    /// Transfers from this page still waiting in the queue, with labels.
    pub(super) transfer_waiting: Rc<RefCell<Vec<(crate::scheduler::CancellationToken, String)>>>,
    pub(super) transfer_title: Label,
    pub(super) transfer_detail: Label,
    pub(super) empty_box: GtkBox,
    pub(super) empty_label: Label,
    pub(super) tab_label: Label,
    /// Set once the tab is closed; late results are then ignored.
    closed: Rc<Cell<bool>>,
}

impl BrowserPage {
    #[allow(clippy::too_many_arguments)] // shared window widgets passed through
    pub(super) fn new(
        state: AppState,
        window: ApplicationWindow,
        status: Label,
        disk_status: Label,
        disk_bar: gtk::LevelBar,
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
        // Not set_pixbuf_column: finished thumbnails are drawn over the
        // row's icon without changing the row, because a row change makes
        // GtkIconView measure every item again.
        let shown_thumbnails = Rc::<RefCell<thumbnails::Shown>>::default();
        let picture = CellRendererPixbuf::new();
        gtk::prelude::CellLayoutExt::pack_start(&icon_view, &picture, false);
        let shown = Rc::clone(&shown_thumbnails);
        gtk::prelude::CellLayoutExt::set_cell_data_func(
            &icon_view,
            &picture,
            Some(Box::new(move |_, cell, model, iter| {
                let uri: String = model
                    .value(iter, ICON_PATH_COLUMN)
                    .get()
                    .unwrap_or_default();
                let pixbuf = shown.borrow().get(&uri).cloned().or_else(|| {
                    model
                        .value(iter, ICON_COLUMN)
                        .get::<gdk_pixbuf::Pixbuf>()
                        .ok()
                });
                cell.set_property("pixbuf", pixbuf);
            })),
        );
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
            column.set_fixed_width(width.max(100));
        }
        list_view.set_fixed_height_mode(true);

        let icon_scroll = ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        icon_scroll.set_policy(PolicyType::Automatic, PolicyType::Automatic);
        icon_scroll.set_shadow_type(ShadowType::None);
        icon_scroll.add(&icon_view);

        let list_scroll = ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        list_scroll.set_policy(PolicyType::Automatic, PolicyType::Automatic);
        list_scroll.set_shadow_type(ShadowType::None);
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
            thumbnail_requested: Rc::default(),
            closed: Rc::default(),
            picture,
            shown_thumbnails,
            thumbnail_epoch: std::sync::Arc::default(),
            thumbnail_sender: Rc::default(),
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
            disk_bar,
            transfer_bar,
            transfer_card,
            transfer_cancel: Rc::new(RefCell::new(None)),
            transfer_waiting: Rc::default(),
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

    /// Release a closed tab. Its widgets' signal handlers hold clones of
    /// the page, which holds the widgets: without this neither is freed.
    pub(super) fn dispose(&self) {
        if self.closed.replace(true) {
            return;
        }
        self.cancel_scan();
        self.generation.set(self.generation.get().wrapping_add(1));
        if let Some(monitor) = self.dir_monitor.borrow_mut().take() {
            monitor.cancel();
        }
        self.clear_models();
        self.entries.borrow_mut().clear();
        self.entry_index.borrow_mut().clear();
        self.thumbnail_sender.borrow_mut().take();
        // A transfer started here still reports into these widgets.
        if self.transfer_cancel.borrow().is_some() || !self.transfer_waiting.borrow().is_empty() {
            return;
        }
        // Destroying a widget disconnects its handlers. Closing a window
        // that holds it does that without `unsafe`.
        let bin = gtk::Window::new(gtk::WindowType::Toplevel);
        if let Some(parent) = self.root.parent() {
            if let Ok(parent) = parent.downcast::<gtk::Container>() {
                parent.remove(&self.root);
            }
        }
        bin.add(&self.root);
        bin.realize();
        bin.close();
    }

    /// The window is going away (GTK destroys the widgets itself): end
    /// the background channel that keeps the page alive.
    pub(super) fn release_background(&self) {
        self.closed.set(true);
        self.thumbnail_sender.borrow_mut().take();
    }

    pub(super) fn is_closed(&self) -> bool {
        self.closed.get()
    }

    pub(super) fn connect_signals(&self) {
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

    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_zoom(&self) -> i32 {
        self.zoom.get()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_path(&self) -> PathBuf {
        self.path.borrow().clone()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_entry_index(&self, name: &str) -> Option<usize> {
        self.entries
            .borrow()
            .iter()
            .position(|entry| entry.path.file_name().is_some_and(|n| n == name))
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_selected_paths(&self) -> Vec<PathBuf> {
        self.selected_paths()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_entry_count(&self) -> usize {
        self.entries.borrow().len()
    }
    /// A weak handle on the page's widgets, to check that closing frees them.
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_weak_root(&self) -> glib::WeakRef<GtkBox> {
        self.root.downgrade()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_reload_as_list(&self) {
        self.set_view_mode(ViewMode::Detailed);
        self.reload();
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_model_lens(&self) -> (i32, i32) {
        (
            self.icon_store.iter_n_children(None),
            self.list_store.iter_n_children(None),
        )
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_select(&self, index: usize) {
        // Both views allow multiple selection and select_path only
        // adds, so clear first: tests expect exactly this one item
        // selected (a stale earlier selection can make a later
        // transfer hit a replace-conflict dialog and block).
        self.icon_view.unselect_all();
        self.list_view.selection().unselect_all();
        let tree_path = gtk::TreePath::from_indicesv(&[index as i32]);
        self.icon_view.select_path(&tree_path);
        self.list_view.selection().select_path(&tree_path);
    }

    pub(super) fn main_window(&self) -> Option<MainWindow> {
        self.state
            .windows
            .borrow()
            .iter()
            .find(|candidate| candidate.window == self.window)
            .cloned()
    }

    /// Which pane (0 = main, 1 = split) this page lives in, derived from
    /// the pane's page list so it can never disagree with the notebook.
    pub(super) fn pane_index(&self) -> Option<usize> {
        self.main_window()
            .and_then(|main| main.pane_index_of(&self.root))
    }

    pub(super) fn in_second_pane(&self) -> bool {
        self.pane_index() == Some(1)
    }

    /// Context menu for the folder itself, shown when the right-click does not
    /// land on an item.
    pub(super) fn show_empty_space_menu(&self, event: &gdk::EventButton) {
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

            let open_pane = menu_item("Open in New Pane", "");
            let this_pane = self.clone();
            let pane_target = folder.clone();
            let from_second = self.in_second_pane();
            open_pane.connect_activate(move |_| {
                if let Some(main) = this_pane.main_window() {
                    main.open_in_new_pane(&pane_target, from_second);
                }
            });
            menu.append(&open_pane);

            if self.in_second_pane() {
                let close_pane = menu_item("Close Pane", "");
                let this_close = self.clone();
                close_pane.connect_activate(move |_| {
                    if let Some(main) = this_close.main_window() {
                        main.close_second_pane();
                    }
                });
                menu.append(&close_pane);
            }
            menu.append(&gtk::SeparatorMenuItem::new());
        }

        if in_trash {
            let restore = menu_item("Restore from Trash", "");
            let this = self.clone();
            restore.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.restore_selection();
                }
            });
            menu.append(&restore);

            let empty_trash = menu_item("Empty Trash", "");
            let this = self.clone();
            empty_trash.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.empty_trash();
                }
            });
            menu.append(&empty_trash);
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
            crate::properties::show_properties(&this.window, &properties_folder);
        });
        if !in_trash {
            menu.append(&copy_path_submenu(self.clone(), Some(folder.clone())));
        }
        menu.append(&properties);

        menu.show_all();
        menu.popup_easy(event.button(), event.time());
    }

    pub(super) fn on_button_press(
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
        if self.in_listing() {
            if let Some(tree_path) = tree_path {
                self.mark_for_context_menu(&tree_path);
                self.show_listing_menu(&tree_path, event);
            }
            return glib::Propagation::Stop;
        }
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

        if context_entry
            .as_ref()
            .is_some_and(|entry| entry.is_directory)
        {
            let open_pane = menu_item("Open in New Pane", "");
            let this_pane = self.clone();
            let pane_target = context_entry
                .as_ref()
                .map(|entry| entry.path.clone())
                .unwrap_or_default();
            let from_second = self.in_second_pane();
            open_pane.connect_activate(move |_| {
                if let Some(main) = this_pane.main_window() {
                    main.open_in_new_pane(&pane_target, from_second);
                }
            });
            menu.append(&open_pane);
        }

        if let Some(entry) = &context_entry {
            if !entry.is_directory {
                menu.append(&open_with_menu_item(
                    &self.window,
                    &entry.path,
                    &self.state.config.borrow().terminal_command.clone(),
                ));
            }
            if !entry.is_directory && !in_trash && is_picture(&entry.path) {
                let wallpaper = menu_item("Set as Wallpaper", "");
                let this = self.clone();
                let picture = entry.path.clone();
                wallpaper.connect_activate(move |_| {
                    set_wallpaper(&this.state, &this.window, &picture);
                });
                menu.append(&wallpaper);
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

            // Dual-pane transfers act on the current selection; the
            // clicked item was marked selected above.
            let dual_open = self.main_window().is_some_and(|main| main.dual.get());
            if dual_open && !self.selected_paths().is_empty() {
                let copy_other = menu_item("Copy to Other Pane", "");
                let this = self.clone();
                copy_other.connect_activate(move |_| {
                    if let Some(main) = this.main_window() {
                        main.copy_move_to_other_pane(this.clone(), false);
                    }
                });
                menu.append(&copy_other);

                let move_other = menu_item("Move to Other Pane", "");
                let this = self.clone();
                move_other.connect_activate(move |_| {
                    if let Some(main) = this.main_window() {
                        main.copy_move_to_other_pane(this.clone(), true);
                    }
                });
                menu.append(&move_other);
            }
        }

        if !in_trash {
            let duplicate = menu_item("Duplicate", "Ctrl+D");
            let this = self.clone();
            duplicate.connect_activate(move |_| {
                if let Some(main) = this.main_window() {
                    main.duplicate_selection();
                }
            });
            menu.append(&duplicate);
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

        if !in_trash {
            self.append_custom_actions(&menu);
        }
        menu.append(&gtk::SeparatorMenuItem::new());
        let properties = menu_item("Properties", "");
        let this = self.clone();
        properties.connect_activate(move |_| {
            let paths = this.selected_paths();
            if let Some(path) = paths.first() {
                crate::properties::show_properties(&this.window, path);
            }
        });
        menu.append(&properties);
        menu.show_all();
        let _ = widget;
        menu.popup_easy(event.button(), event.time());
        glib::Propagation::Stop
    }

    pub(super) fn activate_path(&self, tree_path: &TreePath) {
        let Some(entry) = self.entry_at(tree_path) else {
            return;
        };
        if self.path.borrow().as_path() == Path::new(TRASH_VIEW_PATH) {
            // Trash payloads are never opened directly; use Restore.
            self.set_status("Restore the item to open it");
            return;
        }
        if self.path.borrow().as_path() == Path::new(APPLICATIONS_VIEW_PATH) {
            launch_application(&self.window, &entry.path);
        } else if entry.is_directory {
            self.navigate_to(entry.path.clone(), true);
        } else {
            launch_path(Some(&self.window), &entry.path);
        }
    }

    pub(super) fn in_listing(&self) -> bool {
        is_listing_path(&self.path.borrow())
    }

    /// Context menu for computer:// and applications://: opening only,
    /// no operations that would change the listed files.
    fn show_listing_menu(&self, tree_path: &TreePath, event: &gdk::EventButton) {
        let menu = gtk::Menu::new();
        let open = menu_item("Open", "");
        let this = self.clone();
        let target = tree_path.clone();
        open.connect_activate(move |_| this.activate_path(&target));
        menu.append(&open);
        let properties = menu_item("Properties", "");
        let this = self.clone();
        properties.connect_activate(move |_| {
            if let Some(path) = this.selected_paths().first() {
                crate::properties::show_properties(&this.window, path);
            }
        });
        menu.append(&properties);
        menu.show_all();
        menu.popup_easy(event.button(), event.time());
    }

    pub(super) fn entry_at(&self, tree_path: &TreePath) -> Option<FileEntry> {
        let index = tree_path.indices().first().copied()? as usize;
        self.entries.borrow().get(index).cloned()
    }

    /// Folder a drop at (`x`, `y`) lands in: the folder under the pointer,
    /// or the open folder when dropped over a file / empty space.
    pub(super) fn in_trash(&self) -> bool {
        self.path.borrow().as_path() == Path::new(TRASH_VIEW_PATH)
            || TrashContext::default().is_files_dir(&self.path.borrow())
    }

    /// Selected rows of the list view. While it is detached from its
    /// model, asking GTK for them panics, so there are none.
    pub(super) fn list_selection(&self) -> Vec<TreePath> {
        if self.list_view.model().is_none() {
            return Vec::new();
        }
        self.list_view.selection().selected_rows().0
    }

    pub(super) fn selected_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if self.stack.visible_child_name().as_deref() == Some("list") {
            for path in self.list_selection() {
                if let Some(iter) = self.list_store.iter(&path) {
                    if let Ok(value) = self
                        .list_store
                        .value(&iter, LIST_PATH_COLUMN)
                        .get::<String>()
                    {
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
    pub(super) fn copy_paths_to_clipboard(&self, paths: &[PathBuf], as_uri: bool) {
        if paths.is_empty() {
            return;
        }
        set_clipboard_text(&crate::format::copy_path_text(paths, as_uri));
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
    pub(super) fn mark_for_context_menu(&self, tree_path: &TreePath) {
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
    pub(super) fn select_all(&self) {
        if self.stack.visible_child_name().as_deref() == Some("list") {
            self.list_view.selection().select_all();
        } else {
            self.icon_view.select_all();
        }
    }
}

/// Judged by name, as the icons are.
fn is_picture(path: &Path) -> bool {
    let (kind, _) = gio::content_type_guess(Some(path), &[]);
    gio::content_type_get_mime_type(&kind).is_some_and(|mime| mime.starts_with("image/"))
}
