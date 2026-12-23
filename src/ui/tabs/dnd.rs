//! Drag-and-drop for browser tabs: sources, drop targets, and hover marking.

use super::*;

impl BrowserPage {
    pub(crate) fn setup_drag_and_drop(&self) {
        // These views are both drag sources and drop destinations.
        // Register the destination first, then turn the widget into a
        // source; a later dest registration would clear the source.
        self.setup_drop_target(&self.icon_view, true);
        self.setup_drop_target(&self.list_view, false);
        self.setup_drag_source(&self.icon_view);
        self.setup_drag_source(&self.list_view);
    }

    pub(crate) fn setup_drag_source(&self, widget: &impl IsA<gtk::Widget>) {
        widget.drag_source_set(
            gdk::ModifierType::BUTTON1_MASK,
            &crate::dnd::uri_targets(),
            gdk::DragAction::MOVE | gdk::DragAction::COPY,
        );

        let this = self.clone();
        widget.connect_drag_data_get(move |_, _, data, info, _| {
            if info != crate::dnd::URI_INFO || this.in_listing() {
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

    pub(crate) fn setup_drop_target(&self, widget: &impl IsA<gtk::Widget>, is_icon_view: bool) {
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
            if is_virtual_path(&this.path.borrow()) && !this.in_trash() {
                context.drag_finish(false, false, time);
                return;
            }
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

    pub(crate) fn drop_destination_at(&self, is_icon_view: bool, x: i32, y: i32) -> PathBuf {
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

    pub(crate) fn mark_drop_target(&self, is_icon_view: bool, tree_path: Option<TreePath>) {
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

    pub(crate) fn remove_drop_mark(&self, hover: &DropHover) {
        if !hover.selected_by_us {
            return;
        }
        if hover.is_icon_view {
            self.icon_view.unselect_path(&hover.tree_path);
        } else {
            self.list_view.selection().unselect_path(&hover.tree_path);
        }
    }

    pub(crate) fn clear_drop_target(&self) {
        if let Some(previous) = self.drag_hover.borrow_mut().take() {
            self.remove_drop_mark(&previous);
        }
    }
}
