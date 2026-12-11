//! Browser tabs: one `BrowserPage` per tab (views, scanning, drag-and-drop).

use super::*;

#[derive(Clone)]
pub(super) struct DropHover {
    pub(super) is_icon_view: bool,
    pub(super) tree_path: TreePath,
    pub(super) selected_by_us: bool,
}

#[derive(Clone)]
pub(super) struct BrowserPage {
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
    pub(super) transfer_bar: gtk::ProgressBar,
    pub(super) transfer_card: GtkBox,
    pub(super) transfer_title: Label,
    pub(super) transfer_detail: Label,
    pub(super) empty_box: GtkBox,
    pub(super) empty_label: Label,
    pub(super) tab_label: Label,
}

impl BrowserPage {
    #[allow(clippy::too_many_arguments)] // shared window widgets passed through
    pub(super) fn new(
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

    pub(super) fn setup_drag_and_drop(&self) {
        // These views are both drag sources and drop destinations.
        // Register the destination first, then turn the widget into a
        // source; a later dest registration would clear the source.
        self.setup_drop_target(&self.icon_view, true);
        self.setup_drop_target(&self.list_view, false);
        self.setup_drag_source(&self.icon_view);
        self.setup_drag_source(&self.list_view);
    }

    pub(super) fn setup_drag_source(&self, widget: &impl IsA<gtk::Widget>) {
        widget.drag_source_set(
            gdk::ModifierType::BUTTON1_MASK,
            &crate::dnd::uri_targets(),
            gdk::DragAction::MOVE | gdk::DragAction::COPY,
        );

        let this = self.clone();
        widget.connect_drag_data_get(move |_, _, data, info, _| {
            if info != crate::dnd::URI_INFO {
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

    pub(super) fn setup_drop_target(&self, widget: &impl IsA<gtk::Widget>, is_icon_view: bool) {
        // See setup_sidebar_drop: handle the drop ourselves so gtk_drag_finish
        // runs exactly once.
        widget.drag_dest_set(
            DestDefaults::MOTION | DestDefaults::HIGHLIGHT,
            &crate::dnd::drop_targets(),
            gdk::DragAction::MOVE | gdk::DragAction::COPY,
        );

        let this = self.clone();
        widget.connect_drag_drop(move |widget, context, x, y, time| {
            match widget.drag_dest_find_target(context, None) {
                Some(target) if target.name() == crate::dnd::XDS_TARGET => {
                    // XDS direct save: advertise the destination path on
                    // the source window before requesting its data.
                    let dest_dir = this.drop_destination_at(is_icon_view, x, y);
                    if crate::dnd::xds_prepare(&context.source_window(), &dest_dir) {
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
            if info == crate::dnd::XDS_INFO {
                match data.data().first().copied() {
                    Some(b'S') => {
                        this.reload();
                        this.set_status("Saved by direct save");
                    }
                    Some(b'F') => {
                        crate::dnd::xds_clear_target(&context.source_window());
                        this.set_status("Direct save fallback not supported");
                    }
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

    pub(super) fn main_window(&self) -> Option<MainWindow> {
        self.state
            .windows
            .borrow()
            .iter()
            .find(|candidate| candidate.window == self.window)
            .cloned()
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
        if entry.is_directory {
            self.navigate_to(entry.path.clone(), true);
        } else {
            launch_path(Some(&self.window), &entry.path);
        }
    }

    pub(super) fn entry_at(&self, tree_path: &TreePath) -> Option<FileEntry> {
        let index = tree_path.indices().first().copied()? as usize;
        self.entries.borrow().get(index).cloned()
    }

    /// Folder a drop at (`x`, `y`) lands in: the folder under the pointer,
    /// or the open folder when dropped over a file / empty space.
    pub(super) fn drop_destination_at(&self, is_icon_view: bool, x: i32, y: i32) -> PathBuf {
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

    pub(super) fn in_trash(&self) -> bool {
        TrashContext::default().is_files_dir(&self.path.borrow())
    }

    pub(super) fn selected_paths(&self) -> Vec<PathBuf> {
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
    pub(super) fn mark_drop_target(&self, is_icon_view: bool, tree_path: Option<TreePath>) {
        {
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
        }

        if let Some(previous) = self.drag_hover.borrow_mut().take() {
            self.remove_drop_mark(&previous);
        }
        let Some(tree_path) = tree_path else {
            return;
        };
        let selected = if is_icon_view {
            self.icon_view.path_is_selected(&tree_path)
        } else {
            self.list_view.selection().path_is_selected(&tree_path)
        };
        if !selected {
            if is_icon_view {
                self.icon_view.select_path(&tree_path);
            } else {
                self.list_view.selection().select_path(&tree_path);
            }
        }
        *self.drag_hover.borrow_mut() = Some(DropHover {
            is_icon_view,
            tree_path,
            selected_by_us: !selected,
        });
    }

    pub(super) fn remove_drop_mark(&self, hover: &DropHover) {
        if !hover.selected_by_us {
            return;
        }
        if hover.is_icon_view {
            self.icon_view.unselect_path(&hover.tree_path);
        } else {
            self.list_view.selection().unselect_path(&hover.tree_path);
        }
    }

    pub(super) fn clear_drop_target(&self) {
        if let Some(previous) = self.drag_hover.borrow_mut().take() {
            self.remove_drop_mark(&previous);
        }
    }

    pub(super) fn select_all(&self) {
        if self.stack.visible_child_name().as_deref() == Some("list") {
            self.list_view.selection().select_all();
        } else {
            self.icon_view.select_all();
        }
    }

    pub(super) fn navigate_to(&self, target: PathBuf, record_history: bool) {
        let target = resolve_path_for(&self.path.borrow(), &target);
        let metadata = match fs::metadata(&target) {
            Ok(metadata) => metadata,
            Err(error) => {
                crate::dialogs::show_error(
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

    pub(super) fn load_directory(&self, directory: PathBuf, generation: u64) {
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
                    crate::dialogs::show_error(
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

    pub(super) fn start_search(&self, pattern: String) {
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

    pub(super) fn apply_entries(&self, entries: Vec<FileEntry>, extra: Option<String>) {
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
            // Bounded by the scheduler's WorkBudget: at most N rows and
            // at most ~8ms of work per idle tick, so huge folders cannot
            // freeze the main loop.
            let budget = crate::scheduler::WorkBudget::default();
            let batch = budget.batch_for_display(page.view_mode.get() == ViewMode::Thumbnail);
            let mut end = (start + batch).min(total);
            let entries = page.entries.borrow();
            let started = Instant::now();
            for (offset, entry) in entries.iter().skip(start).take(batch).enumerate() {
                page.append_row(entry);
                if budget.deadline_exceeded(started.elapsed()) {
                    end = start + offset + 1;
                    break;
                }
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
    pub(super) fn row_values(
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
            crate::format::format_size(entry.size)
        };
        let kind = type_description(entry);
        let modified = entry
            .modified
            .map(crate::format::format_time)
            .unwrap_or_else(|| String::from("—"));
        (icon, list_icon, name, uri, size, kind, modified)
    }

    pub(super) fn append_row(&self, entry: &FileEntry) {
        let index = self.icon_store.iter_n_children(None).max(0) as usize;
        self.insert_row(entry, index);
    }

    /// Insert `entry`'s rows at `index` in both stores (append when at end).
    pub(super) fn insert_row(&self, entry: &FileEntry, index: usize) {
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
    pub(super) fn update_row(&self, entry: &FileEntry, index: usize) {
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

    pub(super) fn clear_models(&self) {
        self.icon_store.clear();
        self.list_store.clear();
        self.entries.borrow_mut().clear();
        self.entry_index.borrow_mut().clear();
        self.populate_index.set(0);
    }

    pub(super) fn cancel_scan(&self) {
        if let Some(token) = self.cancel.borrow_mut().take() {
            token.cancel();
        }
    }

    pub(super) fn reload(&self) {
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

    pub(super) fn go_back(&self) {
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

    pub(super) fn go_forward(&self) {
        let index = self.history_index.get();
        let target = self.history.borrow().get(index + 1).cloned();
        if let Some(target) = target {
            self.history_index.set(index + 1);
            self.navigate_to(target, false);
        }
    }

    pub(super) fn go_up(&self) {
        let parent = self.path.borrow().parent().map(Path::to_path_buf);
        if let Some(parent) = parent {
            self.navigate_to(parent, true);
        }
    }

    pub(super) fn set_hidden(&self, enabled: bool) {
        if self.hidden.get() == enabled {
            return;
        }
        self.hidden.set(enabled);
        self.reload();
    }

    pub(super) fn set_sort(&self, sort: SortOptions) {
        self.sort.set(sort);
        {
            let mut config = self.state.config.borrow_mut();
            config.sort = sort;
        }
        self.state.save_config();
        self.reload();
    }

    pub(super) fn set_view_mode(&self, mode: ViewMode) {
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
    pub(super) fn apply_folder_view_mode(&self, target: &Path) {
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

    pub(super) fn icon_px(&self) -> i32 {
        let base = if self.view_mode.get() == ViewMode::Thumbnail {
            THUMB_VIEW_ICON_PX
        } else {
            ICON_VIEW_PX
        };
        (base + self.zoom.get() * ICON_ZOOM_STEP).clamp(24, 240)
    }

    pub(super) fn thumbnail_px(&self) -> i32 {
        (THUMB_VIEW_IMAGE_PX + self.zoom.get() * ICON_ZOOM_STEP * 2).clamp(64, 480)
    }

    pub(super) fn list_icon_px(&self) -> i32 {
        if self.view_mode.get() == ViewMode::Compact {
            (14 + self.zoom.get() * 2).clamp(12, 32)
        } else {
            (LIST_ICON_PX + self.zoom.get() * 4).clamp(12, 48)
        }
    }

    pub(super) fn item_width(&self) -> i32 {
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

    pub(super) fn set_zoom(&self, zoom: i32) {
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

    pub(super) fn apply_view_mode(&self) {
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

    pub(super) fn apply_config_visibility(&self) {
        let config = self.state.config.borrow();
        let single_click = config.single_click;
        drop(config);
        self.icon_view.set_activate_on_single_click(single_click);
        self.list_view.set_activate_on_single_click(single_click);
    }

    pub(super) fn sync_location(&self) {
        self.location
            .set_text(&self.path.borrow().to_string_lossy());
        self.location.set_position(-1);
    }

    pub(super) fn update_title(&self) {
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

    pub(super) fn set_status(&self, text: &str) {
        *self.status_text.borrow_mut() = text.to_owned();
        if self.is_active.get() {
            self.status.set_text(text);
        }
    }

    /// Show transfer progress (text + determinate bar, or pulsing when
    /// `fraction` is None) in the shared status bar.
    pub(super) fn show_transfer(&self, title: &str, detail: &str, fraction: Option<f64>) {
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

    pub(super) fn hide_transfer(&self) {
        self.transfer_card.set_visible(false);
        self.transfer_bar.set_fraction(0.0);
    }

    pub(super) fn show_status(&self) {
        self.update_status();
    }

    /// Show the centered placeholder when the view has no entries.
    pub(super) fn sync_empty_state(&self) {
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

    pub(super) fn update_status(&self) {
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
                crate::format::format_size(total)
            )
        };
        self.set_status(&text);
        self.update_disk_space();
    }

    pub(super) fn update_disk_space(&self) {
        if !self.is_active.get() {
            return;
        }
        let path = self.path.borrow().clone();
        match crate::format::disk_space(path.as_path()) {
            Some((free, total)) => {
                self.disk_status
                    .set_text(&format!("{} free", crate::format::format_gb(free)));
                self.disk_status.set_tooltip_text(Some(&format!(
                    "{} free of {}",
                    crate::format::format_gb(free),
                    crate::format::format_gb(total)
                )));
            }
            None => {
                self.disk_status.set_text("");
                self.disk_status.set_tooltip_text(None);
            }
        }
    }

    pub(super) fn update_selection_status(&self) {
        if self.is_active.get() {
            self.update_status();
        }
    }

    /// Compress the current selection into a new archive in the current folder.
    pub(super) fn compress_selection(&self, format: ArchiveFormat) {
        let sources = self.selected_paths();
        if sources.is_empty() {
            return;
        }
        let directory = self.path.borrow().clone();
        let destination = match archive::default_archive_path(&directory, &sources, format) {
            Ok(path) => path,
            Err(error) => {
                crate::dialogs::show_error(
                    Some(&self.window),
                    &format!("Cannot compress: {error}"),
                );
                return;
            }
        };
        let name = destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let total_bytes: u64 = sources
            .iter()
            .map(|source| crate::format::transfer_source_bytes(source))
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
    pub(super) fn extract_selection(&self, choose_folder: bool) {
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

    pub(super) fn drop_paths(&self, destination: PathBuf, paths: Vec<PathBuf>, copy: bool) {
        if paths.is_empty() {
            return;
        }
        if !destination.is_dir() {
            crate::dialogs::show_error(
                Some(&self.window),
                &format!("{} is not a folder", destination.display()),
            );
            return;
        }

        let trash = TrashContext::default();
        if trash.is_files_dir(&destination) {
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
                .any(|source| crate::transfer::cross_device(source, &destination));

        // Plan on the UI thread so the conflict prompt can run before any
        // worker starts touching the filesystem. The worker only receives the
        // resulting transfer list.
        let mut transfers = match crate::transfer::plan_drop(&destination, paths, copy) {
            Ok(transfers) => transfers,
            Err(error) => {
                crate::dialogs::show_error(Some(&self.window), &error);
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
            match crate::dialogs::ask_replace_conflicts(&self.window, &conflicts) {
                crate::dialogs::ConflictChoice::Cancel => return,
                crate::dialogs::ConflictChoice::Skip => {
                    transfers.retain(|transfer| !transfer.exists)
                }
                crate::dialogs::ConflictChoice::Replace => {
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
            .map(|transfer| crate::format::transfer_source_bytes(&transfer.source))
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

    pub(super) fn spawn_operation<F>(&self, label: &str, operation: F)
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
                    crate::dialogs::show_error(Some(&page.window), &error);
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
    pub(super) fn spawn_operation_with_progress<F>(&self, label: &str, operation: F)
    where
        F: FnOnce(&(dyn Fn(u64, Option<u64>, &str) + Send + Sync)) -> Result<String, String>
            + Send
            + 'static,
    {
        self.show_transfer(label, "", Some(0.0));
        let page = self.clone();
        let label = label.to_owned();
        let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
        receiver.attach(
            None,
            move |event: crate::transfer::TransferEvent| match event {
                crate::transfer::TransferEvent::Progress(done, total, name) => {
                    let (detail, fraction) = match total {
                        Some(total) if total > 0 => {
                            let fraction = done as f64 / total as f64;
                            (
                                format!("{name} — {:.0}%", (fraction * 100.0).clamp(0.0, 100.0)),
                                Some(fraction),
                            )
                        }
                        _ if done > 0 => (
                            format!("{name} ({})", crate::format::format_size(done)),
                            None,
                        ),
                        _ => (format!("{name}…"), None),
                    };
                    page.show_transfer(&label, &detail, fraction);
                    glib::ControlFlow::Continue
                }
                crate::transfer::TransferEvent::Done(result) => {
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
                            crate::dialogs::show_error(Some(&page.window), &error);
                        }
                    }
                    glib::ControlFlow::Break
                }
            },
        );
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
                        let _ = sender.send(crate::transfer::TransferEvent::Progress(
                            done,
                            total,
                            name.to_owned(),
                        ));
                    }
                }
            };
            let result = operation(&progress);
            let _ = sender.send(crate::transfer::TransferEvent::Done(result));
        });
    }
}

pub(super) fn token2_cancelled(page: &BrowserPage) -> bool {
    page.cancel
        .borrow()
        .as_ref()
        .map(ScanCancellation::is_cancelled)
        .unwrap_or(false)
}

impl BrowserPage {
    pub(super) fn stop_directory_watch(&self) {
        *self.dir_monitor.borrow_mut() = None;
        self.reload_pending.set(false);
        self.monitor_batch.borrow_mut().clear();
        self.monitor_full.set(false);
    }

    pub(super) fn watch_directory(&self, directory: &Path) {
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
    pub(super) fn process_monitor_batch(&self) {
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
    pub(super) fn upsert_entry(&self, path: &Path) {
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

    pub(super) fn insert_or_update_entry(&self, entry: FileEntry) {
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

    pub(super) fn insert_entry_at(&self, entry: FileEntry, index: usize) {
        self.entries.borrow_mut().insert(index, entry.clone());
        self.rebuild_entry_index_from(index);
        self.insert_row(&entry, index);
    }

    pub(super) fn remove_entry(&self, path: &Path) {
        // End the index borrow before mutating it in remove_entry_at;
        // holding it across the call panics (RefCell already borrowed).
        let index = self.entry_index.borrow().get(path).copied();
        if let Some(index) = index {
            self.remove_entry_at(index);
        }
    }

    pub(super) fn remove_entry_at(&self, index: usize) {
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

    pub(super) fn rebuild_entry_index_from(&self, start: usize) {
        let entries = self.entries.borrow();
        let mut index = self.entry_index.borrow_mut();
        for (position, entry) in entries.iter().enumerate().skip(start) {
            index.insert(entry.path.clone(), position);
        }
    }

    pub(super) fn entry_is_selected(&self, index: usize) -> bool {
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

    pub(super) fn select_entry_at(&self, index: usize) {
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

impl MainWindow {
    pub(super) fn active_page(&self) -> Option<BrowserPage> {
        let index = self.notebook.current_page()? as usize;
        self.pages.borrow().get(index).cloned()
    }

    pub(super) fn open_path(&self, path: &Path, new_tab: bool) {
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
            Err(error) => crate::dialogs::show_error(
                Some(&self.window),
                &format!("Cannot open {}: {error}", path.display()),
            ),
        }
    }

    pub(super) fn add_tab(&self, path: PathBuf) {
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

    pub(super) fn close_page(&self, page: &BrowserPage) {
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

    pub(super) fn on_page_switch(&self) {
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

    pub(super) fn update_navigation_buttons(&self) {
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
}
