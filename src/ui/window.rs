//! Main window construction and signal wiring.

use super::*;

impl MainWindow {
    pub(crate) fn new(state: AppState) -> Self {
        let config = state.config.borrow();
        let window = ApplicationWindow::builder()
            .application(&state.app)
            .title("Folnix")
            .default_width(config.window_width)
            .default_height(config.window_height)
            .build();
        if config.window_position_saved {
            window.move_(config.window_x, config.window_y);
        }
        if config.window_maximized {
            window.maximize();
        }

        // No title bar and no window close button: an empty zero-height
        // titlebar keeps client-side rounded corners and shadow while the
        // toolbar lives in the side pane. Quit with Ctrl+Q (or the menu);
        // the toolbar row doubles as the drag handle.
        let titlebar = GtkBox::new(Orientation::Horizontal, 0);
        titlebar.set_widget_name("folnix-titlebar");
        titlebar.set_size_request(-1, 0);
        window.set_titlebar(Some(&titlebar));
        let toolbar = GtkBox::new(Orientation::Horizontal, 0);
        toolbar.set_widget_name("folnix-toolbar");

        let location = Entry::new();
        location.set_widget_name("folnix-location");
        location.set_icon_from_icon_name(EntryIconPosition::Primary, Some("folder-symbolic"));
        location.set_icon_tooltip_text(EntryIconPosition::Primary, Some("Current location"));
        location.set_placeholder_text(Some("Location"));
        location.set_width_chars(12);
        location.set_hexpand(true);

        let menu_button = toolbar_button("open-menu-symbolic", "Menu");

        let back = toolbar_button("go-previous-symbolic", "Back (Alt+Left)");
        let forward = toolbar_button("go-next-symbolic", "Forward (Alt+Right)");
        let up = toolbar_button("go-up-symbolic", "Up (Alt+Up)");

        for button in [&back, &forward, &up, &menu_button] {
            button.set_valign(Align::Center);
        }
        toolbar.pack_start(&back, false, false, 0);
        toolbar.pack_start(&forward, false, false, 0);
        toolbar.pack_start(&up, false, false, 0);
        toolbar.pack_end(&menu_button, false, false, 0);
        // Drag the window by the toolbar's empty space.
        let toolbar_events = gtk::EventBox::new();
        toolbar_events.set_widget_name("folnix-toolbar-drag");
        toolbar_events.add(&toolbar);
        {
            let window = window.clone();
            toolbar_events.connect_button_press_event(move |_, event| {
                if event.button() == 1 {
                    let (x, y) = event.root();
                    window.begin_move_drag(1, x as i32, y as i32, event.time());
                }
                glib::Propagation::Proceed
            });
        }

        // Rectangular search bar at the top of the right pane,
        // in the top row beside the address bar (packed below).
        let search_entry = SearchEntry::new();
        search_entry.set_widget_name("folnix-search");
        search_entry.set_placeholder_text(Some("Search…"));
        search_entry.set_hexpand(true);
        search_entry.set_tooltip_text(Some("Find files (Ctrl+F)"));

        let sidebar_store = ListStore::new(&[
            gdk_pixbuf::Pixbuf::static_type(),
            glib::Type::STRING,
            glib::Type::STRING,
        ]);
        let sidebar = TreeView::with_model(&sidebar_store);
        // Inset the places list by the search field's 12px side
        // margins so selection rectangles match its width exactly.
        sidebar.set_margin_start(12);
        sidebar.set_margin_end(12);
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
        glib::object::ObjectExt::set_property(&sidebar_icon, "xpad", 10u32);
        glib::object::ObjectExt::set_property(&sidebar_icon, "ypad", 8u32);
        gtk::prelude::CellLayoutExt::pack_start(&sidebar_column, &sidebar_icon, false);
        gtk::prelude::CellLayoutExt::add_attribute(&sidebar_column, &sidebar_icon, "pixbuf", 0);
        let sidebar_text = CellRendererText::new();
        sidebar_text.set_ellipsize(pango::EllipsizeMode::End);
        glib::object::ObjectExt::set_property(&sidebar_text, "xpad", 4u32);
        glib::object::ObjectExt::set_property(&sidebar_text, "ypad", 8u32);
        gtk::prelude::CellLayoutExt::pack_start(&sidebar_column, &sidebar_text, true);
        gtk::prelude::CellLayoutExt::add_attribute(&sidebar_column, &sidebar_text, "text", 1);
        sidebar.append_column(&sidebar_column);
        // Match the search field height to the measured places-row
        // height so both sidebar rectangles stay the same size on
        // any theme/font (row height is theme-dependent). The drawn
        // height is driven by CSS min-height, so measurement results
        // are applied through a user-priority provider (the
        // stylesheet's 39px is the floor/default). Measurements are
        // taken on size-allocate and once more on idle (font
        // metrics can settle late); only ever raised, never lowered.
        let applied_search_min_height = std::rc::Rc::new(std::cell::Cell::new(39));
        let search_for_sidebar = search_entry.clone();
        let location_for_sidebar = location.clone();
        let sidebar_column_for_height = sidebar_column.clone();
        let apply_measured_row_height = {
            let applied = applied_search_min_height.clone();
            move |search: &SearchEntry, location: &Entry, row_height: i32| {
                if row_height <= 0 {
                    return;
                }
                let target = (row_height - 2).max(39);
                if target > applied.get() {
                    applied.set(target);
                    let provider = gtk::CssProvider::new();
                    let _ = provider.load_from_data(
                        format!("#folnix-search {{ min-height: {target}px; }}").as_bytes(),
                    );
                    search
                        .style_context()
                        .add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_USER);
                    // The address bar matches the search pill's height.
                    let provider = gtk::CssProvider::new();
                    let _ = provider.load_from_data(
                        format!("#folnix-location {{ min-height: {target}px; }}").as_bytes(),
                    );
                    location
                        .style_context()
                        .add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_USER);
                }
            }
        };
        sidebar.connect_size_allocate(move |sidebar, _allocation| {
            if !sidebar.is_realized() {
                return;
            }
            let first = gtk::TreePath::from_indicesv(&[0]);
            let second = gtk::TreePath::from_indicesv(&[1]);
            let first_area = sidebar.cell_area(Some(&first), Some(&sidebar_column_for_height));
            let second_area = sidebar.cell_area(Some(&second), Some(&sidebar_column_for_height));
            let stride = second_area.y() - first_area.y();
            let row_height = if stride > 0 {
                stride
            } else {
                first_area.height()
            };
            apply_measured_row_height(&search_for_sidebar, &location_for_sidebar, row_height);
        });
        let search_for_idle = search_entry.clone();
        let location_for_idle = location.clone();
        let column_for_idle = sidebar_column.clone();
        let applied_for_idle = applied_search_min_height.clone();
        sidebar.connect_map(move |sidebar| {
            let sidebar = sidebar.clone();
            let search_for_idle = search_for_idle.clone();
            let location_for_idle = location_for_idle.clone();
            let column_for_idle = column_for_idle.clone();
            let applied_for_idle = applied_for_idle.clone();
            glib::idle_add_local_once(move || {
                if !sidebar.is_realized() {
                    return;
                }
                let first = gtk::TreePath::from_indicesv(&[0]);
                let second = gtk::TreePath::from_indicesv(&[1]);
                let first_area = sidebar.cell_area(Some(&first), Some(&column_for_idle));
                let second_area = sidebar.cell_area(Some(&second), Some(&column_for_idle));
                let stride = second_area.y() - first_area.y();
                let row_height = if stride > 0 {
                    stride
                } else {
                    first_area.height()
                };
                if row_height > 0 {
                    let target = (row_height - 2).max(39);
                    if target > applied_for_idle.get() {
                        applied_for_idle.set(target);
                        let provider = gtk::CssProvider::new();
                        let _ = provider.load_from_data(
                            format!("#folnix-search {{ min-height: {target}px; }}").as_bytes(),
                        );
                        search_for_idle
                            .style_context()
                            .add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_USER);
                        let provider = gtk::CssProvider::new();
                        let _ = provider.load_from_data(
                            format!("#folnix-location {{ min-height: {target}px; }}").as_bytes(),
                        );
                        location_for_idle
                            .style_context()
                            .add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_USER);
                    }
                }
            });
        });

        // Folder-tree sidebar (Preferences: directory-tree mode):
        // same columns/store shape, lazily expanded by row_activated
        // / test-expand in sidebar.rs.
        let tree_store = gtk::TreeStore::new(&[
            gdk_pixbuf::Pixbuf::static_type(),
            glib::Type::STRING,
            glib::Type::STRING,
        ]);
        let tree_view = TreeView::with_model(&tree_store);
        tree_view.set_margin_start(12);
        tree_view.set_margin_end(12);
        tree_view.set_headers_visible(false);
        tree_view.set_enable_search(false);
        tree_view.set_activate_on_single_click(true);
        tree_view.set_hover_selection(false);
        tree_view.set_can_focus(true);
        let tree_column = TreeViewColumn::new();
        let tree_icon = CellRendererPixbuf::new();
        glib::object::ObjectExt::set_property(&tree_icon, "xpad", 10u32);
        glib::object::ObjectExt::set_property(&tree_icon, "ypad", 8u32);
        gtk::prelude::CellLayoutExt::pack_start(&tree_column, &tree_icon, false);
        gtk::prelude::CellLayoutExt::add_attribute(&tree_column, &tree_icon, "pixbuf", 0);
        let tree_text = CellRendererText::new();
        tree_text.set_ellipsize(pango::EllipsizeMode::End);
        glib::object::ObjectExt::set_property(&tree_text, "xpad", 4u32);
        glib::object::ObjectExt::set_property(&tree_text, "ypad", 8u32);
        gtk::prelude::CellLayoutExt::pack_start(&tree_column, &tree_text, true);
        gtk::prelude::CellLayoutExt::add_attribute(&tree_column, &tree_text, "text", 1);
        tree_view.append_column(&tree_column);
        tree_view.set_visible(config.side_pane_mode == SidePaneMode::DirectoryTree);
        sidebar.set_visible(config.side_pane_mode != SidePaneMode::DirectoryTree);

        let sidebar_scroll =
            ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        sidebar_scroll.set_policy(PolicyType::Never, PolicyType::Automatic);
        // Overlay scrolling: no persistent scrollbar in the side
        // pane; it appears only while actually scrolling (mouse
        // wheel / touchpad / arrow keys keep working regardless).
        sidebar_scroll.set_overlay_scrolling(true);
        sidebar_scroll.set_shadow_type(ShadowType::None);
        // One child per scrolled window: stack places + tree in a box.
        let sidebar_stack = GtkBox::new(Orientation::Vertical, 0);
        sidebar_stack.pack_start(&sidebar, true, true, 0);
        sidebar_stack.pack_start(&tree_view, true, true, 0);
        sidebar_scroll.add(&sidebar_stack);
        let sidebar_box = GtkBox::new(Orientation::Vertical, 0);
        // Name the box (not the treeview) so the background spans the full
        // height even when the treeview is shorter than the pane.
        sidebar_box.set_widget_name("folnix-sidebar");
        // All toolbar controls live in the side pane, above the
        // places list.
        sidebar_box.pack_start(&toolbar_events, false, false, 0);
        sidebar_box.pack_start(&sidebar_scroll, true, true, 0);

        let notebook = Notebook::new();
        notebook.set_scrollable(true);
        notebook.set_show_border(false);
        notebook.set_widget_name("folnix-notebook");

        // Second notebook for the dual-pane (split) view; hidden until
        // "Open in New Pane" (or the Dual Pane menu toggle) shows it.
        let notebook2 = Notebook::new();
        notebook2.set_scrollable(true);
        notebook2.set_show_border(false);
        notebook2.set_widget_name("folnix-notebook2");
        // `no_show_all` keeps the window's show_all() from making the
        // second pane visible before it is requested; explicit
        // set_visible(true) still works.
        notebook2.set_no_show_all(true);
        notebook2.set_visible(false);

        let close_pane = Button::from_icon_name(Some("window-close-symbolic"), IconSize::Menu);
        close_pane.set_relief(ReliefStyle::None);
        close_pane.set_focus_on_click(false);
        close_pane.set_tooltip_text(Some("Close pane"));
        close_pane.style_context().add_class("flat");
        notebook2.set_action_widget(&close_pane, gtk::PackType::End);
        close_pane.show_all();

        let split_pane = gtk::Paned::new(Orientation::Horizontal);
        // Handle is a single 2px line (see APP_CSS), not wide.
        split_pane.pack1(&notebook, true, false);
        split_pane.pack2(&notebook2, true, false);

        let status = Label::new(Some("Ready"));
        status.set_halign(Align::Start);
        status.set_ellipsize(pango::EllipsizeMode::End);
        status.set_widget_name("folnix-status");
        let disk_status = Label::new(None);
        disk_status.set_halign(Align::End);
        disk_status.set_ellipsize(pango::EllipsizeMode::End);
        disk_status.set_widget_name("folnix-disk-status");
        disk_status.style_context().add_class("dim-label");
        // Disk-usage slider beside the "N free" label: filled in
        // proportion to space used on the current folder's device.
        let disk_bar = gtk::LevelBar::new();
        disk_bar.set_min_value(0.0);
        disk_bar.set_max_value(1.0);
        disk_bar.set_value(0.0);
        disk_bar.set_widget_name("folnix-disk-slider");
        disk_bar.set_size_request(100, -1);
        disk_bar.set_valign(Align::Center);
        disk_bar.set_visible(false);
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
        transfer_card.set_widget_name("folnix-transfer");
        transfer_card.set_halign(Align::End);
        transfer_card.set_valign(Align::End);
        transfer_card.set_margin_end(12);
        transfer_card.set_margin_bottom(12);
        transfer_card.pack_start(&transfer_title, false, false, 0);
        transfer_card.pack_start(&transfer_detail, false, false, 0);
        transfer_card.pack_start(&transfer_bar, false, false, 0);
        let transfer_cancel_button = Button::with_label("Cancel");
        transfer_cancel_button.set_halign(Align::End);
        transfer_card.pack_start(&transfer_cancel_button, false, false, 0);
        transfer_card.set_visible(false);

        let overlay = gtk::Overlay::new();
        overlay.add(&split_pane);
        overlay.add_overlay(&transfer_card);

        let status_bar = GtkBox::new(Orientation::Horizontal, 0);
        status_bar.set_widget_name("folnix-statusbar");
        status_bar.pack_start(&status, true, true, 0);
        status_bar.pack_end(&disk_status, false, false, 0);
        status_bar.pack_end(&disk_bar, false, false, 6);

        // Right column: search bar (left) and address bar (right)
        // on top, then the tabs, then the status bar. The sidebar
        // (toolbar + places) spans the full window height.
        let right_column = GtkBox::new(Orientation::Vertical, 0);
        right_column.set_widget_name("folnix-main");
        let top_bar = GtkBox::new(Orientation::Horizontal, 0);
        top_bar.set_widget_name("folnix-topbar");
        top_bar.pack_start(&search_entry, true, true, 0);
        top_bar.pack_start(&location, true, true, 0);
        right_column.pack_start(&top_bar, false, false, 0);
        right_column.pack_start(&overlay, true, true, 0);
        right_column.pack_end(&status_bar, false, false, 0);
        let pane = Paned::new(Orientation::Horizontal);
        // The handle is the only visible divider (see APP_CSS paned rules).
        pane.pack1(&sidebar_box, false, false);
        pane.pack2(&right_column, true, false);
        pane.set_position(config.side_pane_width);
        window.add(&pane);
        drop(config);

        let main_window = Self {
            state,
            window,
            panes: [Pane::new(notebook), Pane::new(notebook2)],
            split_pane,
            dual: Rc::new(Cell::new(false)),
            split_ratio: Rc::new(Cell::new(0.5)),
            split_dragging: Rc::new(Cell::new(false)),
            close_pane,
            active_second: Rc::new(Cell::new(false)),
            status,
            back,
            forward,
            up,
            location,
            menu_button,
            search_entry,
            disk_status,
            disk_bar,
            sidebar,
            sidebar_box,
            sidebar_store,
            tree_view,
            tree_store,
            tree_loaded: Rc::new(RefCell::new(std::collections::HashSet::new())),
            pane,
            status_bar,
            volume_monitor: gio::VolumeMonitor::get(),
            transfer_bar,
            transfer_card,
            transfer_cancel_button,
            transfer_title,
            transfer_detail,
        };

        main_window.connect_signals();
        main_window.load_sidebar();
        main_window.load_tree_roots();
        main_window.window.show_all();
        // show_all() unhides every descendant; the transfer bar and the
        // second pane must start (and stay) hidden until requested.
        main_window.transfer_card.set_visible(false);
        main_window.panes[1].notebook.set_visible(false);
        main_window.apply_config_visibility();
        main_window
    }

    /// Back/Forward/Up buttons and the location entry.
    fn connect_navigation_signals(&self) {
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
    }

    /// Notebook tab switching and side-pane resizing.
    fn connect_notebook_signals(&self) {
        for (index, pane) in self.panes.iter().enumerate() {
            let second = index == 1;
            let this = self.clone();
            pane.notebook.connect_switch_page(move |_, _, _| {
                this.on_page_switch_pane(second);
            });
        }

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
        self.close_pane
            .connect_clicked(move |_| this.close_second_pane());

        // Remember the divider ratio while the user drags it, and re-apply
        // it when the window is resized so both panes keep their share.
        // Only an explicit drag updates the ratio; GTK may also clamp the
        // divider during layout, which must not be remembered.
        let this = self.clone();
        self.split_pane.connect_button_press_event(move |_, _| {
            this.split_dragging.set(true);
            glib::Propagation::Proceed
        });

        let this = self.clone();
        self.split_pane
            .connect_button_release_event(move |pane, _| {
                this.split_dragging.set(false);
                let width = pane.allocated_width();
                if width > 0 {
                    this.split_ratio
                        .set(f64::from(pane.position()) / f64::from(width));
                }
                glib::Propagation::Proceed
            });

        let this = self.clone();
        self.split_pane
            .connect_size_allocate(move |pane, allocation| {
                if !this.dual.get() || this.split_dragging.get() {
                    return;
                }
                let width = allocation.width();
                if width <= 0 {
                    return;
                }
                let ratio = clamp_split_ratio(this.split_ratio.get());
                let target = (f64::from(width) * ratio).round() as i32;
                if (pane.position() - target).abs() > 1 {
                    pane.set_position(target);
                }
                // Repaint both children where the handle used to sit; the
                // wide handle is painted by the paned itself on X11.
                pane.queue_draw();
            });
    }

    /// Sidebar activation and its context menu.
    fn connect_sidebar_signals(&self) {
        // The icons are recoloured to the theme's text colour; rebuild the
        // list when a theme or light/dark switch changes that colour.
        // Folder tree: expand lazily on first open; activate navigates.
        let this = self.clone();
        self.tree_view
            .connect_test_expand_row(move |_view, iter, _path| {
                this.expand_tree_row(iter);
                glib::Propagation::Proceed
            });
        let this = self.clone();
        self.tree_view.connect_row_activated(move |view, path, _| {
            let model = match view.model() {
                Some(model) => model,
                None => return,
            };
            let Some(iter) = model.iter(path) else { return };
            if let Some(target) = this.tree_row_path(&iter) {
                if target.is_dir() {
                    if let Some(page) = this.active_page() {
                        page.navigate_to(target, true);
                    }
                }
            }
        });

        let this = self.clone();
        self.sidebar.connect_style_updated(move |view| {
            if !sidebar_icon_color_is_current(&widget_foreground(view)) {
                this.load_sidebar();
            }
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
            if uri == TRASH_VIEW_PATH {
                this.open_path(Path::new(&uri), false);
            } else if let Some(path) = bookmarks::uri_to_path(&uri) {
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
            if uri == TRASH_VIEW_PATH {
                // Right-click menu for the Trash place itself.
                let menu2 = gtk::Menu::new();
                let open = menu_item("Open", "");
                let t = this.clone();
                open.connect_activate(move |_| t.open_path(Path::new(TRASH_VIEW_PATH), false));
                menu2.append(&open);
                let empty = menu_item("Empty Trash", "");
                let t2 = this.clone();
                empty.connect_activate(move |_| t2.empty_trash());
                menu2.append(&empty);
                menu2.show_all();
                menu2.popup_easy(event.button(), event.time());
                return glib::Propagation::Stop;
            }
            let Some(target) = bookmarks::uri_to_path(&uri) else {
                return glib::Propagation::Proceed;
            };

            this.show_sidebar_context_menu(target, event);
            glib::Propagation::Stop
        });
    }

    /// Inline sidebar search entry (activate = search, Esc = clear).
    fn connect_search_signals(&self) {
        let this = self.clone();
        self.search_entry.connect_activate(move |entry| {
            if let Some(page) = this.active_page() {
                page.start_search(entry.text().to_string());
                // Return keyboard focus to the file view so results
                // can be browsed immediately.
                if page.stack.visible_child_name().as_deref() == Some("list") {
                    page.list_view.grab_focus();
                } else {
                    page.icon_view.grab_focus();
                }
            }
        });

        let this = self.clone();
        self.search_entry.connect_stop_search(move |entry| {
            entry.set_text("");
            this.hide_search();
            if let Some(page) = this.active_page() {
                page.reload();
            }
        });
    }

    /// Window key handling, main menu button, close/destroy cleanup.
    fn connect_window_signals(&self) {
        let this = self.clone();
        self.window
            .connect_key_press_event(move |_, event| this.on_key_press(event));

        let this = self.clone();
        self.menu_button
            .connect_clicked(move |button| this.show_main_menu(button));

        let this = self.clone();
        self.transfer_cancel_button.connect_clicked(move |_| {
            if let Some(page) = this.active_page() {
                page.cancel_transfer();
            }
        });

        let this = self.clone();
        self.window.connect_delete_event(move |window, _| {
            this.state.save_window_state(window);
            this.state.save_config();
            glib::Propagation::Proceed
        });

        let this = self.clone();
        self.window.connect_destroy(move |window| {
            for page in this.all_pages().iter() {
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
    }

    pub(crate) fn connect_signals(&self) {
        self.connect_navigation_signals();
        self.connect_notebook_signals();
        self.connect_sidebar_signals();
        self.connect_search_signals();
        self.connect_window_signals();
        self.setup_sidebar_drop();
        self.connect_volume_monitor();
    }

    pub(crate) fn reload_active(&self) {
        if let Some(page) = self.active_page() {
            page.reload();
        }
    }

    /// Flip the side pane's visibility (hamburger menu "Show Side
    /// Pane" or F9 — the shortcut is the only way back when the
    /// side pane, and its toolbar, is hidden).
    pub(crate) fn toggle_side_pane(&self) {
        let show = !self.sidebar_box.is_visible();
        self.state.config.borrow_mut().show_side_pane = show;
        self.state.save_config();
        self.apply_config_visibility();
    }

    pub(crate) fn show_main_menu(&self, button: &Button) {
        let menu = gtk::Menu::new();
        let page = self.active_page();

        if page.as_ref().map(BrowserPage::in_trash).unwrap_or(false) {
            let restore = menu_item("Restore from Trash", "");
            let this = self.clone();
            restore.connect_activate(move |_| this.restore_selection());
            menu.append(&restore);
            menu.append(&gtk::SeparatorMenuItem::new());
        }

        // Reload and the side-pane toggle live here instead of the
        // toolbar (the toolbar only keeps Back/Forward/Up + address bar).
        let reload = menu_item("Reload", "F5");
        let this = self.clone();
        reload.connect_activate(move |_| this.reload_active());
        menu.append(&reload);

        let side_pane = gtk::CheckMenuItem::with_label(crate::i18n::translate("Show Side Pane"));
        side_pane.set_tooltip_text(Some("F9"));
        side_pane.set_active(self.sidebar_box.is_visible());
        let this = self.clone();
        side_pane.connect_activate(move |_| this.toggle_side_pane());
        menu.append(&side_pane);
        menu.append(&gtk::SeparatorMenuItem::new());

        // "Dual Pane" lives in Preferences, not here.
        if self.dual.get() {
            let close_pane = menu_item("Close Pane", "");
            let this = self.clone();
            close_pane.connect_activate(move |_| this.close_second_pane());
            menu.append(&close_pane);
        }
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

        let quit = menu_item("Quit", "Ctrl+Q");
        let this = self.clone();
        quit.connect_activate(move |_| this.state.app.quit());
        menu.append(&quit);

        menu.show_all();
        // Keep the popup inside the window: right-align it under the
        // hamburger, clamped to the window rectangle (a plain
        // popup_at_widget can spill past the window's edges when the
        // window is small or parked at a screen corner).
        let (_, natural) = menu.preferred_size();
        let alloc = button.allocation();
        let (bx, by) = button
            .translate_coordinates(&self.window, alloc.x(), alloc.y())
            .unwrap_or((alloc.x(), alloc.y()));
        let (_, my) = clamped_menu_origin(
            bx + alloc.width(),
            by + alloc.height(),
            natural.width,
            natural.height,
            self.window.allocated_width(),
            self.window.allocated_height(),
        );
        if let Some(gdk_window) = self.window.window() {
            // Anchor by the menu's right edge (NorthEast/NorthEast on
            // a 1px rect at the clamped right position): the menu then
            // extends left from inside the window no matter what its
            // measured width was, instead of spilling past the edge.
            let right = clamped_menu_right(
                bx + alloc.width(),
                natural.width,
                self.window.allocated_width(),
            );
            let rect = gdk::Rectangle::new(right - 1, my, 1, 1);
            menu.popup_at_rect(
                &gdk_window,
                &rect,
                gdk::Gravity::NorthEast,
                gdk::Gravity::NorthEast,
                None,
            );
        } else {
            menu.popup_at_widget(
                button,
                gdk::Gravity::SouthEast,
                gdk::Gravity::NorthEast,
                None,
            );
        }
    }

    pub(crate) fn on_key_press(&self, event: &gdk::EventKey) -> glib::Propagation {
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
        // Toggle the side pane (and with it the toolbar, which
        // lives there now). Before the entry-focus guard so it
        // works from the search/location entries too.
        if key == keyname::F9 {
            self.toggle_side_pane();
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
    /// Context menu for a sidebar place (open/paste/properties/volume actions).
    fn show_sidebar_context_menu(&self, target: PathBuf, event: &gdk::EventButton) {
        let this = self.clone();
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

        if target.is_dir() {
            let open_pane = menu_item("Open in New Pane", "");
            let this_pane = this.clone();
            let pane_target = target.clone();
            open_pane.connect_activate(move |_| {
                this_pane.open_in_new_pane(&pane_target, false);
            });
            menu.append(&open_pane);
        }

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
    }
}
