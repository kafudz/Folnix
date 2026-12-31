//! Tab view population: applying entries, zoom/px sizing, status line.

use super::*;
use crate::i18n::translate_args as trf;

/// Pure sizing math for the icon views (zoom clamped by the caller).
pub(super) fn icon_px_for(mode: ViewMode, zoom: i32) -> i32 {
    let base = if mode == ViewMode::Thumbnail {
        THUMB_VIEW_ICON_PX
    } else {
        ICON_VIEW_PX
    };
    (base + zoom * ICON_ZOOM_STEP).clamp(24, 240)
}

pub(super) fn thumbnail_px_for(zoom: i32) -> i32 {
    (THUMB_VIEW_IMAGE_PX + zoom * ICON_ZOOM_STEP * 2).clamp(64, 480)
}

pub(super) fn list_icon_px_for(mode: ViewMode, zoom: i32) -> i32 {
    if mode == ViewMode::Compact {
        (14 + zoom * 2).clamp(12, 32)
    } else {
        (LIST_ICON_PX + zoom * 4).clamp(12, 48)
    }
}

pub(super) fn item_width_for(mode: ViewMode, zoom: i32) -> i32 {
    if mode == ViewMode::Thumbnail {
        // GtkIconView doubles the text wrap width when a pixbuf renderer
        // is present.  Half the thumbnail width plus the cell padding
        // keeps labels wrapping inside the cell instead of widening the
        // column and collapsing the grid to a single column.
        (thumbnail_px_for(zoom) / 2 + 24).clamp(56, 480)
    } else {
        let padding = ICON_VIEW_ITEM_WIDTH - ICON_VIEW_PX;
        (icon_px_for(mode, zoom) + padding).clamp(64, 320)
    }
}

/// Above this many entries a grid is shown as a list instead.
const GRID_LIMIT: usize = 20_000;

/// Above this many entries the views are detached while filling.
const DETACHED_FILL_ABOVE: usize = 1_000;

impl BrowserPage {
    pub(crate) fn apply_entries(&self, entries: Vec<FileEntry>, extra: Option<String>) {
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
        self.apply_view_mode();
        let page = self.clone();
        let generation = self.generation.get();
        if page.entries.borrow().is_empty() {
            page.update_status();
            return;
        }
        // Big folders are filled off-screen and shown once; small ones
        // appear row by row as before.
        if page.entries.borrow().len() > DETACHED_FILL_ABOVE {
            page.detach_views();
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
                page.attach_views();
                page.update_status();
                glib::ControlFlow::Break
            } else {
                page.set_status(&format!("Loading… {end}/{total}"));
                glib::ControlFlow::Continue
            }
        });
    }

    /// Display values for one entry's rows in both stores.
    pub(crate) fn row_values(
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
        // Until a thumbnail arrives, the file type's icon is shown at the
        // size the view uses, so rows do not jump when it does.
        let icon = self.thumbnail(entry).unwrap_or_else(|| {
            let px = if self.view_mode.get() == ViewMode::Thumbnail {
                self.thumbnail_px()
            } else {
                self.icon_px()
            };
            load_icon(&self.state, entry, px)
        });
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

    pub(crate) fn append_row(&self, entry: &FileEntry) {
        let index = self.icon_store.iter_n_children(None).max(0) as usize;
        self.insert_row(entry, index);
    }

    /// Insert `entry`'s rows at `index` in both stores (append when at end).
    pub(crate) fn insert_row(&self, entry: &FileEntry, index: usize) {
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
    pub(crate) fn update_row(&self, entry: &FileEntry, index: usize) {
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

    /// Take the views off their models. An attached `GtkIconView` walks
    /// every item on each insert or removal, which is quadratic for a
    /// big folder.
    fn detach_views(&self) {
        self.icon_view.set_model(None::<&ListStore>);
        self.list_view.set_model(None::<&ListStore>);
    }

    /// Give the visible view its model; the hidden one stays empty, so it
    /// costs no time or memory.
    fn attach_views(&self) {
        // Decided from the mode: the stack reports no visible child until
        // the page has been shown.
        if matches!(self.shown_mode(), ViewMode::Icon | ViewMode::Thumbnail) {
            self.list_view.set_model(None::<&ListStore>);
            if self.icon_view.model().is_none() {
                self.icon_view.set_model(Some(&self.icon_store));
            }
        } else {
            self.icon_view.set_model(None::<&ListStore>);
            if self.list_view.model().is_none() {
                self.list_view.set_model(Some(&self.list_store));
            }
        }
    }

    /// Whether a big folder is still being filled off-screen.
    fn filling_detached(&self) -> bool {
        let total = self.entries.borrow().len();
        total > DETACHED_FILL_ABOVE && self.populate_index.get() < total
    }

    pub(crate) fn clear_models(&self) {
        self.drop_thumbnail_jobs();
        self.detach_views();
        self.icon_store.clear();
        self.list_store.clear();
        self.attach_views();
        self.entries.borrow_mut().clear();
        self.entry_index.borrow_mut().clear();
        self.populate_index.set(0);
    }

    pub(crate) fn cancel_scan(&self) {
        if let Some(token) = self.cancel.borrow_mut().take() {
            token.cancel();
        }
    }

    pub(crate) fn set_hidden(&self, enabled: bool) {
        if self.hidden.get() == enabled {
            return;
        }
        self.hidden.set(enabled);
        self.reload();
    }

    pub(crate) fn set_sort(&self, sort: SortOptions) {
        self.sort.set(sort);
        {
            let mut config = self.state.config.borrow_mut();
            config.sort = sort;
        }
        self.state.save_config();
        self.reload();
    }

    pub(crate) fn set_view_mode(&self, mode: ViewMode) {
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
    pub(crate) fn apply_folder_view_mode(&self, target: &Path) {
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

    pub(crate) fn icon_px(&self) -> i32 {
        icon_px_for(self.view_mode.get(), self.zoom.get())
    }

    pub(crate) fn thumbnail_px(&self) -> i32 {
        thumbnail_px_for(self.zoom.get())
    }

    pub(crate) fn list_icon_px(&self) -> i32 {
        list_icon_px_for(self.view_mode.get(), self.zoom.get())
    }

    pub(crate) fn item_width(&self) -> i32 {
        item_width_for(self.view_mode.get(), self.zoom.get())
    }

    pub(crate) fn set_zoom(&self, zoom: i32) {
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

    /// The view in use: the chosen one, except that a huge folder is not
    /// shown as a grid. `GtkIconView` measures every item at once, which
    /// freezes the window. The saved preference is not changed.
    fn shown_mode(&self) -> ViewMode {
        let mode = self.view_mode.get();
        if self.entries.borrow().len() > GRID_LIMIT
            && matches!(mode, ViewMode::Icon | ViewMode::Thumbnail)
        {
            ViewMode::Detailed
        } else {
            mode
        }
    }

    pub(crate) fn apply_view_mode(&self) {
        let mode = self.shown_mode();
        if mode == ViewMode::Icon || mode == ViewMode::Thumbnail {
            self.stack.set_visible_child_name("icons");
            self.icon_view.set_item_width(self.item_width());
            // A fixed height, so a late thumbnail moves nothing.
            let px = if mode == ViewMode::Thumbnail {
                self.thumbnail_px()
            } else {
                self.icon_px()
            };
            self.picture.set_fixed_size(-1, px);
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
        if !self.filling_detached() {
            self.attach_views();
        }
        self.apply_config_visibility();
        self.update_selection_status();
    }

    pub(crate) fn apply_config_visibility(&self) {
        let config = self.state.config.borrow();
        let single_click = config.single_click;
        drop(config);
        self.icon_view.set_activate_on_single_click(single_click);
        self.list_view.set_activate_on_single_click(single_click);
    }

    pub(crate) fn sync_location(&self) {
        // Leading spaces are display-only padding widening the
        // gap between the entry's folder icon and the path text
        // (GtkEntry ignores its CSS icon-spacing property and
        // icon margins in this build). Any reader of the entry
        // text must trim it — the activate handler does.
        self.location
            .set_text(&format!("   {}", self.path.borrow().to_string_lossy()));
        self.location.set_position(-1);
    }

    pub(crate) fn update_title(&self) {
        let label = if self.search_mode.get() {
            format!(
                "Search: {}",
                self.search_pattern.borrow().as_deref().unwrap_or("")
            )
        } else {
            let path = self.path.borrow();
            if path.as_path() == Path::new(APPLICATIONS_VIEW_PATH) {
                crate::i18n::translate("Applications").to_owned()
            } else if path.as_path() == Path::new(TRASH_VIEW_PATH) {
                crate::i18n::translate("Trash").to_owned()
            } else if path.as_path() == Path::new("/") {
                crate::i18n::translate("File System").to_owned()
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
            self.window.set_title(&format!("{label} — Folnix"));
        }
    }

    pub(crate) fn set_status(&self, text: &str) {
        *self.status_text.borrow_mut() = text.to_owned();
        if self.is_active.get() {
            self.status.set_text(text);
        }
    }

    /// Show transfer progress (text + determinate bar, or pulsing when
    /// `fraction` is None) in the shared status bar.
    pub(crate) fn show_transfer(&self, title: &str, detail: &str, fraction: Option<f64>) {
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

    pub(crate) fn hide_transfer(&self) {
        self.transfer_card.set_visible(false);
        self.transfer_bar.set_fraction(0.0);
    }

    pub(crate) fn show_status(&self) {
        self.update_status();
    }

    /// Show the centered placeholder when the view has no entries.
    pub(crate) fn sync_empty_state(&self) {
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

    pub(crate) fn update_status(&self) {
        let count = self.entries.borrow().len();
        let base = if let Some(extra) = self.status_extra.borrow().as_ref() {
            format!("{extra} — {}", trf("{} item(s)", &[&count]))
        } else {
            trf("{} item(s)", &[&count])
        };
        let base = if self.shown_mode() != self.view_mode.get() {
            format!(
                "{base}, {}",
                crate::i18n::translate("shown as a list because the folder is very large")
            )
        } else {
            base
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
                "{base} — {}",
                trf(
                    "{} selected ({})",
                    &[&selected_count, &crate::format::format_size(total)]
                )
            )
        };
        self.set_status(&text);
        self.update_disk_space();
    }

    pub(crate) fn update_disk_space(&self) {
        if !self.is_active.get() {
            return;
        }
        let path = self.path.borrow().clone();
        match crate::format::disk_space(path.as_path()) {
            Some((free, total)) => {
                self.disk_status
                    .set_text(&trf("{} free", &[&crate::format::format_gb(free)]));
                let tooltip = format!(
                    "{} free of {}",
                    crate::format::format_gb(free),
                    crate::format::format_gb(total)
                );
                self.disk_status.set_tooltip_text(Some(&tooltip));
                self.disk_bar.set_tooltip_text(Some(&tooltip));
                self.disk_bar
                    .set_value(crate::format::disk_used_fraction(free, total));
                self.disk_bar.set_visible(true);
            }
            None => {
                self.disk_status.set_text("");
                self.disk_status.set_tooltip_text(None);
                self.disk_bar.set_tooltip_text(None);
                self.disk_bar.set_value(0.0);
                self.disk_bar.set_visible(false);
            }
        }
    }

    pub(crate) fn update_selection_status(&self) {
        if self.is_active.get() {
            self.update_status();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_sizes_clamp_at_extremes() {
        assert_eq!(icon_px_for(ViewMode::Icon, 0), ICON_VIEW_PX);
        assert_eq!(icon_px_for(ViewMode::Icon, 100), 240);
        assert_eq!(icon_px_for(ViewMode::Icon, -100), 24);
        assert_eq!(thumbnail_px_for(100), 480);
        assert_eq!(thumbnail_px_for(-100), 64);
        assert_eq!(list_icon_px_for(ViewMode::Detailed, 100), 48);
        assert_eq!(list_icon_px_for(ViewMode::Compact, -100), 12);
    }

    #[test]
    fn thumbnail_and_compact_sizing_differ() {
        assert!(icon_px_for(ViewMode::Thumbnail, 0) > icon_px_for(ViewMode::Icon, 0));
        assert!(list_icon_px_for(ViewMode::Compact, 0) < list_icon_px_for(ViewMode::Detailed, 0));
        assert!(item_width_for(ViewMode::Thumbnail, 0) > item_width_for(ViewMode::Icon, 0));
    }
}
