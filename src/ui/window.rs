//! Main window construction and signal wiring.

use super::*;
use crate::i18n::translate as tr;
use crate::ui::queue;

impl MainWindow {
    pub(crate) fn new(state: AppState) -> Self {
        let config = state.config.borrow();
        // Saved geometry only applies with "Remember last state" on.
        let (width, height) = if config.remember_state {
            (config.window_width, config.window_height)
        } else {
            let defaults = AppConfig::default();
            (defaults.window_width, defaults.window_height)
        };
        let window = ApplicationWindow::builder()
            .application(&state.app)
            .title("Folnix")
            .default_width(width)
            .default_height(height)
            .build();
        if config.remember_state && config.window_position_saved {
            window.move_(config.window_x, config.window_y);
        }
        if config.remember_state && config.window_maximized {
            window.maximize();
        }

        // No title bar: ask the window manager not to decorate. GTK must
        // not draw a frame of its own instead (an empty custom titlebar):
        // its shadow border left stale copies of the window behind while
        // resizing. Quit with Ctrl+Q (or the menu); the toolbar row
        // doubles as the drag handle.
        // FOLNIX_WM_DECORATIONS=1 keeps the window manager's frame.
        if std::env::var_os("FOLNIX_WM_DECORATIONS").is_none_or(|value| value != "1") {
            window.set_decorated(false);
        }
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
        let home_button = toolbar_button("go-home-symbolic", "Home (Alt+Home)");
        let reload_button = toolbar_button("view-refresh-symbolic", "Reload (F5)");
        let bookmark_button = toolbar_button("bookmark-new-symbolic", "Add Bookmark");
        let cut_button = toolbar_button("edit-cut-symbolic", "Cut");
        let copy_button = toolbar_button("edit-copy-symbolic", "Copy");
        let paste_button = toolbar_button("edit-paste-symbolic", "Paste");
        let new_tab_button = toolbar_button("tab-new-symbolic", "New Tab (Ctrl+T)");
        let new_window_button = toolbar_button("window-new-symbolic", "New Window (Ctrl+N)");
        // A toggle, so the button shows whether the second pane is open.
        let new_pane_button = gtk::ToggleButton::new();
        new_pane_button.set_image(Some(&gtk::Image::from_icon_name(
            Some("view-dual-symbolic"),
            IconSize::Menu,
        )));
        new_pane_button.set_relief(ReliefStyle::None);
        new_pane_button.set_focus_on_click(false);
        new_pane_button.set_tooltip_text(Some("New Pane (F3)"));
        new_pane_button.set_valign(Align::Center);
        // A toggle, so the button shows whether the side pane is open.
        let side_pane_button = gtk::ToggleButton::new();
        side_pane_button.set_image(Some(&gtk::Image::from_icon_name(
            Some("sidebar-show-symbolic"),
            IconSize::Menu,
        )));
        side_pane_button.set_relief(ReliefStyle::None);
        side_pane_button.set_focus_on_click(false);
        side_pane_button.set_tooltip_text(Some("Show Side Pane (F9)"));
        side_pane_button.set_valign(Align::Center);

        for button in [
            &back,
            &forward,
            &up,
            &home_button,
            &menu_button,
            &reload_button,
            &bookmark_button,
            &cut_button,
            &copy_button,
            &paste_button,
            &new_tab_button,
            &new_window_button,
        ] {
            button.set_valign(Align::Center);
        }
        // Left-aligned cluster: hamburger, back, forward, up,
        // reload, add bookmark.
        toolbar.pack_start(&side_pane_button, false, false, 0);
        toolbar.pack_start(&menu_button, false, false, 0);
        toolbar.pack_start(&back, false, false, 0);
        toolbar.pack_start(&forward, false, false, 0);
        toolbar.pack_start(&up, false, false, 0);
        toolbar.pack_start(&home_button, false, false, 0);
        toolbar.pack_start(&reload_button, false, false, 0);
        toolbar.pack_start(&bookmark_button, false, false, 0);
        toolbar.pack_start(&gtk::Separator::new(Orientation::Vertical), false, false, 4);
        toolbar.pack_start(&new_tab_button, false, false, 0);
        toolbar.pack_start(&new_window_button, false, false, 0);
        toolbar.pack_start(&new_pane_button, false, false, 0);
        toolbar.pack_start(&gtk::Separator::new(Orientation::Vertical), false, false, 4);
        toolbar.pack_start(&cut_button, false, false, 0);
        toolbar.pack_start(&copy_button, false, false, 0);
        toolbar.pack_start(&paste_button, false, false, 0);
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
        search_entry.set_placeholder_text(Some(tr("Search…")));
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
        // Search bar at the top of the side pane, above the places list.
        sidebar_box.pack_start(&search_entry, false, false, 0);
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

        // Icon size slider for the main pane, left of the disk usage
        // bar; the same steps as Ctrl+Plus / Ctrl+Minus.
        let zoom_slider = gtk::Scale::with_range(
            Orientation::Horizontal,
            f64::from(ICON_ZOOM_MIN),
            f64::from(ICON_ZOOM_MAX),
            1.0,
        );
        zoom_slider.set_widget_name("folnix-zoom-slider");
        zoom_slider.set_draw_value(false);
        zoom_slider.set_round_digits(0);
        zoom_slider.set_size_request(110, -1);
        zoom_slider.set_valign(Align::Center);
        zoom_slider.set_tooltip_text(Some(tr("Icon size")));

        let status_bar = GtkBox::new(Orientation::Horizontal, 0);
        status_bar.set_widget_name("folnix-statusbar");
        status_bar.pack_start(&status, true, true, 0);
        status_bar.pack_end(&disk_status, false, false, 0);
        status_bar.pack_end(&disk_bar, false, false, 6);
        // Packed after the disk bar, so it sits to its left.
        status_bar.pack_end(&zoom_slider, false, false, 6);

        // Right column: address bar (left) and the shorter search
        // bar (right) on top, then the tabs, then the status bar.
        // The sidebar
        // (toolbar + places) spans the full window height.
        let right_column = GtkBox::new(Orientation::Vertical, 0);
        right_column.set_widget_name("folnix-main");
        let top_bar = GtkBox::new(Orientation::Horizontal, 0);
        top_bar.set_widget_name("folnix-topbar");
        // Address bar first (expanding), search bar shorter on
        // the right at its natural width.
        let close_window = toolbar_button("window-close-symbolic", "Close (Ctrl+Q)");
        close_window.set_valign(Align::Center);
        close_window.set_widget_name("folnix-topbar-button");
        {
            let window = window.clone();
            close_window.connect_clicked(move |_| window.close());
        }
        top_bar.pack_start(&location, true, true, 0);
        top_bar.pack_end(&close_window, false, false, 0);
        // Navigation row below the address bar: the Menu / Back /
        // Forward / Up / Reload / Add Bookmark toolbar.
        let nav_row = GtkBox::new(Orientation::Horizontal, 0);
        nav_row.set_widget_name("folnix-navrow");
        nav_row.pack_start(&toolbar_events, false, false, 0);
        right_column.pack_start(&top_bar, false, false, 0);
        right_column.pack_start(&nav_row, false, false, 0);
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
            home_button,
            location,
            menu_button,
            reload_button,
            bookmark_button,
            cut_button,
            copy_button,
            paste_button,
            new_tab_button,
            new_window_button,
            new_pane_button,
            side_pane_button,
            search_entry,
            disk_status,
            disk_bar,
            zoom_slider,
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
        self.home_button
            .connect_clicked(move |_| this.open_path(&home_dir(), false));

        let this = self.clone();
        self.up.connect_clicked(move |_| {
            if let Some(page) = this.active_page() {
                page.go_up();
            }
        });

        let this = self.clone();
        self.reload_button
            .connect_clicked(move |_| this.reload_active());

        let this = self.clone();
        self.bookmark_button
            .connect_clicked(move |_| this.add_active_bookmark());

        let this = self.clone();
        self.new_tab_button
            .connect_clicked(move |_| this.open_new_tab());

        let this = self.clone();
        self.new_window_button
            .connect_clicked(move |_| this.state.open_paths(vec![home_dir()], true));

        let this = self.clone();
        self.new_pane_button.connect_toggled(move |button| {
            // Also fires when sync_pane_button updates it.
            if button.is_active() != this.dual.get() {
                this.toggle_second_pane();
            }
        });

        let this = self.clone();
        self.side_pane_button.connect_toggled(move |button| {
            // Also fires when apply_config_visibility syncs the
            // button, so only act on a real change.
            if button.is_active() != this.sidebar_box.is_visible() {
                this.toggle_side_pane();
            }
        });

        let this = self.clone();
        self.cut_button
            .connect_clicked(move |_| this.cut_selection());

        let this = self.clone();
        self.copy_button
            .connect_clicked(move |_| this.copy_selection());

        let this = self.clone();
        self.paste_button
            .connect_clicked(move |_| this.paste_selection());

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
        self.zoom_slider.connect_value_changed(move |slider| {
            if let Some(page) = this.active_page() {
                page.set_zoom(slider.value().round() as i32);
            }
        });
        // "switch-page" runs before the notebook updates its current
        // page, so resync the slider once it has.
        for pane in &self.panes {
            let this = self.clone();
            pane.notebook.connect_switch_page(move |_, _, _| {
                let this = this.clone();
                glib::idle_add_local_once(move || this.sync_zoom_slider());
            });
        }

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
                // Button events bubble up from the file views; with one
                // pane the position says nothing about the divider.
                if this.dual.get() && width > 0 {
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
            if is_virtual_path(Path::new(&uri)) {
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
            let is_bookmark = this
                .state
                .bookmarks
                .borrow()
                .entries
                .iter()
                .any(|entry| entry.path == target);
            this.show_sidebar_context_menu(target, is_bookmark, event);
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

        self.connect_geometry_autosave();

        let this = self.clone();
        self.window.connect_delete_event(move |_, _| {
            this.save_state();
            glib::Propagation::Proceed
        });

        let this = self.clone();
        self.window.connect_destroy(move |_| {
            for page in this.all_pages().iter() {
                page.stop_directory_watch();
                page.cancel_scan();
                page.generation.set(page.generation.get().wrapping_add(1));
                page.release_background();
            }
            // No saving here: a destroyed window reports default
            // geometry. delete_event and request_quit save before this.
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

    /// A new tab on the folder the active page shows.
    pub(crate) fn open_new_tab(&self) {
        let path = self
            .active_page()
            .map(|page| page.path.borrow().clone())
            .unwrap_or_else(home_dir);
        self.add_tab(path);
    }

    pub(crate) fn reload_active(&self) {
        if let Some(page) = self.active_page() {
            page.reload();
        }
    }

    /// Bookmark the active page's folder (toolbar bookmark button).
    pub(crate) fn add_active_bookmark(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        let path = page.path.borrow().clone();
        // Virtual places (trash://, computer://) are not
        // bookmarkable folders; bookmarking them would store a
        // bogus entry labelled e.g. "trash:".
        if is_virtual_path(&path) {
            return;
        }
        let label = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty());
        let mut bookmarks = self.state.bookmarks.borrow_mut();
        if bookmarks.add(path, label) {
            if let Err(error) = bookmarks.save() {
                drop(bookmarks);
                crate::dialogs::show_error(
                    Some(&self.window),
                    &format!("Cannot save bookmark: {error}"),
                );
                return;
            }
            drop(bookmarks);
            self.rebuild_sidebar();
        }
    }

    /// Flip the side pane's visibility (hamburger menu "Show Side
    /// Pane" or F9).
    pub(crate) fn toggle_side_pane(&self) {
        let show = !self.sidebar_box.is_visible();
        self.state.config.borrow_mut().show_side_pane = show;
        self.state.save_config();
        self.apply_config_visibility();
    }

    /// Save the geometry a moment after the window stops moving or
    /// resizing, so it survives a window that is killed or a session
    /// that ends without closing it.
    fn connect_geometry_autosave(&self) {
        let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
        let schedule = {
            let this = self.clone();
            let pending = pending.clone();
            Rc::new(move || {
                if let Some(source) = pending.borrow_mut().take() {
                    source.remove();
                }
                let this = this.clone();
                let done = pending.clone();
                let source = glib::timeout_add_local_once(
                    std::time::Duration::from_millis(700),
                    move || {
                        done.borrow_mut().take();
                        if this.state.config.borrow().remember_state {
                            this.state.save_window_state(&this.window);
                            this.state.save_config();
                        }
                    },
                );
                *pending.borrow_mut() = Some(source);
            })
        };
        let on_change = schedule.clone();
        self.window.connect_configure_event(move |_, _| {
            on_change();
            false
        });
        self.window.connect_window_state_event(move |_, _| {
            schedule();
            glib::Propagation::Proceed
        });
        self.window.connect_destroy(move |_| {
            if let Some(source) = pending.borrow_mut().take() {
                source.remove();
            }
        });
    }

    /// Quit, asking first if file operations are still queued. Stopping
    /// them waits for the current one to clean up.
    fn request_quit(&self) {
        // Quitting the application does not send the window a close
        // event, so save here too.
        if queue::pending() == 0 {
            self.save_state();
            self.state.app.quit();
            return;
        }
        if !crate::dialogs::confirm_dialog(
            &self.window,
            tr("Stop file operations and quit?"),
            tr("Finished items stay; unfinished copies are removed."),
            tr("Stop and Quit"),
            true,
        ) {
            return;
        }
        self.save_state();
        queue::cancel_all();
        let app = self.state.app.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            if queue::pending() > 0 {
                return glib::ControlFlow::Continue;
            }
            app.quit();
            glib::ControlFlow::Break
        });
    }

    pub(crate) fn show_main_menu(&self, button: &Button) {
        let menu = gtk::Menu::new();
        menu.style_context().add_class("folnix-menu");
        let page = self.active_page();

        if page.as_ref().map(BrowserPage::in_trash).unwrap_or(false) {
            let restore = main_menu_item("edit-undo-symbolic", "Restore from Trash", "");
            let this = self.clone();
            restore.connect_activate(move |_| this.restore_selection());
            menu.append(&restore);
            menu.append(&gtk::SeparatorMenuItem::new());
        }

        // Reload, Add Bookmark and Show Side Pane are toolbar
        // buttons. "Dual Pane" lives in Preferences, not here.
        if self.dual.get() {
            let close_pane = main_menu_item("window-close-symbolic", "Close Pane", "");
            let this = self.clone();
            close_pane.connect_activate(move |_| this.close_second_pane());
            menu.append(&close_pane);
            menu.append(&gtk::SeparatorMenuItem::new());
        }

        let find = main_menu_item("edit-find-symbolic", "Find Files…", "Ctrl+F");
        let this = self.clone();
        find.connect_activate(move |_| this.show_search());
        menu.append(&find);

        let remote = main_menu_item("network-server-symbolic", "Connect to Remote Folder…", "");
        let this = self.clone();
        remote.connect_activate(move |_| {
            let window = this.window.clone();
            glib::idle_add_local_once(move || show_connect_remote(&window));
        });
        menu.append(&remote);
        menu.append(&gtk::SeparatorMenuItem::new());

        let preferences = main_menu_item("preferences-system-symbolic", "Preferences", "");
        let this = self.clone();
        preferences.connect_activate(move |_| {
            // Open after the menu has popped down so the menu's grab cannot
            // swallow clicks on the modal dialog.
            let state = this.state.clone();
            let window = this.window.clone();
            glib::idle_add_local_once(move || state.show_preferences(Some(&window)));
        });
        menu.append(&preferences);

        let custom = main_menu_item("system-run-symbolic", "Custom Actions…", "");
        let this = self.clone();
        custom.connect_activate(move |_| {
            let folder = crate::custom_actions::actions_dir(&glib::user_data_dir());
            match crate::custom_actions::ensure_example(&folder) {
                Ok(()) => this.open_path(&folder, true),
                Err(error) => crate::dialogs::show_error(
                    Some(&this.window),
                    &format!("Cannot create {}: {error}", folder.display()),
                ),
            }
        });
        menu.append(&custom);
        menu.append(&gtk::SeparatorMenuItem::new());

        let about = main_menu_item("help-about-symbolic", "About", "");
        let this = self.clone();
        about.connect_activate(move |_| {
            let window = this.window.clone();
            glib::idle_add_local_once(move || crate::dialogs::show_about(&window));
        });
        menu.append(&about);

        let credits = main_menu_item("system-users-symbolic", "Credits", "");
        let this = self.clone();
        credits.connect_activate(move |_| {
            let window = this.window.clone();
            glib::idle_add_local_once(move || crate::dialogs::show_credits(&window));
        });
        menu.append(&credits);
        menu.append(&gtk::SeparatorMenuItem::new());

        let quit = main_menu_item("application-exit-symbolic", "Quit", "Ctrl+Q");
        let this = self.clone();
        quit.connect_activate(move |_| this.request_quit());
        menu.append(&quit);

        menu.set_reserve_toggle_size(false);
        menu.show_all();
        // The hamburger sits at the left of the toolbar: drop the menu
        // from its left edge. GTK slides it if the screen is too small.
        menu.popup_at_widget(
            button,
            gdk::Gravity::SouthWest,
            gdk::Gravity::NorthWest,
            None,
        );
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
            self.sync_zoom_slider();
            return glib::Propagation::Stop;
        }
        if control && (key == keyname::minus || key == keyname::KP_Subtract) {
            if let Some(page) = self.active_page() {
                page.set_zoom(page.zoom.get() - 1);
            }
            self.sync_zoom_slider();
            return glib::Propagation::Stop;
        }
        if control && (key == keyname::_0 || key == keyname::KP_0) {
            if let Some(page) = self.active_page() {
                page.set_zoom(0);
            }
            self.sync_zoom_slider();
            return glib::Propagation::Stop;
        }
        if control && key == keyname::q {
            self.request_quit();
            return glib::Propagation::Stop;
        }
        // Toggle the side pane (and with it the toolbar, which
        // lives there now). Before the entry-focus guard so it
        // works from the search/location entries too.
        if key == keyname::F3 {
            self.toggle_second_pane();
            return glib::Propagation::Stop;
        }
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
            self.open_new_tab();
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
        if alt && key == keyname::Home {
            self.open_path(&home_dir(), false);
            return glib::Propagation::Stop;
        }
        if control && key == keyname::d {
            self.duplicate_selection();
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
    fn show_sidebar_context_menu(
        &self,
        target: PathBuf,
        is_bookmark: bool,
        event: &gdk::EventButton,
    ) {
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

        if is_bookmark {
            menu.append(&gtk::SeparatorMenuItem::new());
            let remove = menu_item("Remove Bookmark", "");
            let this_remove = this.clone();
            let remove_target = target.clone();
            remove.connect_activate(move |_| {
                let mut bookmarks = this_remove.state.bookmarks.borrow_mut();
                if bookmarks.remove(&remove_target) {
                    let _ = bookmarks.save();
                    drop(bookmarks);
                    this_remove.rebuild_sidebar();
                }
            });
            menu.append(&remove);
        }

        menu.show_all();
        menu.popup_easy(event.button(), event.time());
    }
}
