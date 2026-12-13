//! Tab navigation: history, directory loading, search, and tab management.

use super::*;

/// Pure history bookkeeping for `navigate_to`: drop any forward entries,
/// then append `target` unless it is already the current entry.
pub(super) fn history_push(history: &mut Vec<PathBuf>, index: &mut usize, target: PathBuf) {
    if *index + 1 < history.len() {
        history.truncate(*index + 1);
    }
    if history.last() != Some(&target) {
        history.push(target);
    }
    *index = history.len().saturating_sub(1);
}

/// Pure sensitivity decision for the Back/Forward/Up toolbar buttons:
/// `(back, forward, up)` enabled flags for a history position.
pub(super) fn nav_sensitivity(
    index: usize,
    history_len: usize,
    current: &Path,
) -> (bool, bool, bool) {
    let back = index > 0;
    let forward = index + 1 < history_len;
    let up = current.parent().is_some() && current != Path::new("/");
    (back, forward, up)
}

/// Pure back/forward step: the new index and entry for `delta` (-1/+1),
/// or `None` at the ends of history.
pub(super) fn history_step(
    history: &[PathBuf],
    index: usize,
    delta: i32,
) -> Option<(usize, PathBuf)> {
    let target = index.checked_add_signed(delta as isize)?;
    history.get(target).map(|path| (target, path.clone()))
}

impl BrowserPage {
    pub(crate) fn navigate_to(&self, target: PathBuf, record_history: bool) {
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
            let mut index = self.history_index.get();
            history_push(&mut history, &mut index, target.clone());
            self.history_index.set(index);
        }
        // Refresh Back/Forward/Up sensitivity on every navigation. This
        // used to happen only on tab switch, leaving the buttons stuck
        // disabled after the first folder was opened.
        if self.is_active.get() {
            if let Some(main) = self.main_window() {
                main.update_navigation_buttons();
            }
        }
        self.update_title();
        self.load_directory(target, generation);
    }

    pub(crate) fn load_directory(&self, directory: PathBuf, generation: u64) {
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
        let (sender, receiver) = async_channel::unbounded();
        spawn_forwarder(receiver, move |result: Result<DirectoryScan, ScanError>| {
            if page.generation.get() != generation || token2_cancelled(&page) {
                return false;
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
            false
        });
        thread::spawn(move || {
            let result = scan_directory(&directory, hidden, sort, &token);
            let _ = sender.send_blocking(result);
        });
    }

    pub(crate) fn start_search(&self, pattern: String) {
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
        let (sender, receiver) = async_channel::unbounded();
        spawn_forwarder(
            receiver,
            move |result: Result<search::SearchOutcome, search::SearchError>| {
                if page.generation.get() != generation || token2_cancelled(&page) {
                    return false;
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
                false
            },
        );
        thread::spawn(move || {
            let result = search::search(&root, &options, &token);
            let _ = sender.send_blocking(result);
        });
    }

    pub(crate) fn reload(&self) {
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

    pub(crate) fn go_back(&self) {
        if let Some((index, target)) =
            history_step(&self.history.borrow(), self.history_index.get(), -1)
        {
            self.history_index.set(index);
            self.navigate_to(target, false);
        }
    }

    pub(crate) fn go_forward(&self) {
        if let Some((index, target)) =
            history_step(&self.history.borrow(), self.history_index.get(), 1)
        {
            self.history_index.set(index);
            self.navigate_to(target, false);
        }
    }

    pub(crate) fn go_up(&self) {
        let parent = self.path.borrow().parent().map(Path::to_path_buf);
        if let Some(parent) = parent {
            self.navigate_to(parent, true);
        }
    }
}

pub(crate) fn token2_cancelled(page: &BrowserPage) -> bool {
    page.cancel
        .borrow()
        .as_ref()
        .map(ScanCancellation::is_cancelled)
        .unwrap_or(false)
}

impl MainWindow {
    pub(crate) fn active_page(&self) -> Option<BrowserPage> {
        if self.active_second.get() {
            if let Some(page) = self
                .notebook2
                .current_page()
                .and_then(|index| self.pages2.borrow().get(index as usize).cloned())
            {
                return Some(page);
            }
        }
        let index = self.notebook.current_page()? as usize;
        self.pages.borrow().get(index).cloned()
    }

    /// Open `path` in the other pane, enabling the dual-pane view if it
    /// was hidden. Called from the "Open in New Pane" context menus.
    pub(crate) fn open_in_new_pane(&self, path: &Path, from_second: bool) {
        if !self.dual.get() {
            self.show_second_pane();
        }
        self.add_tab_to(path.to_path_buf(), !from_second);
    }

    /// Show the second pane (positioning the divider at the remembered
    /// ratio, or the middle on first use).
    pub(crate) fn show_second_pane(&self) {
        self.dual.set(true);
        self.notebook2.set_visible(true);
        self.apply_split_position();
        // Re-apply after layout allocates the now-visible second pane
        // (the first measurement only saw the hidden pane's width).
        let this = self.clone();
        glib::idle_add_local_once(move || this.apply_split_position());
        if !self.pages2.borrow().is_empty() {
            self.on_page_switch_pane(true);
        }
    }

    /// Set the divider from the remembered ratio, clamped so neither pane
    /// can collapse entirely.
    fn apply_split_position(&self) {
        let width = self.split_pane.allocated_width();
        if width <= 0 {
            return;
        }
        let ratio = self.split_ratio.get().clamp(0.15, 0.85);
        let target = (f64::from(width) * ratio).round() as i32;
        if self.split_pane.position() != target {
            self.split_pane.set_position(target);
        }
    }

    /// Collapse the second pane without discarding its tabs.
    pub(crate) fn hide_second_pane(&self) {
        self.dual.set(false);
        self.notebook2.set_visible(false);
        self.active_second.set(false);
        self.on_page_switch_pane(false);
    }

    /// Close the second pane and all of its tabs, returning to a single
    /// pane. Exposed by the pane close button and context menu.
    pub(crate) fn close_second_pane(&self) {
        loop {
            let page = self.pages2.borrow().last().cloned();
            let Some(page) = page else { break };
            self.close_page(&page);
        }
        if self.dual.get() {
            self.hide_second_pane();
        }
    }

    /// Toggle dual-pane visibility from the main menu. Opening the
    /// second pane seeds it with a tab on the active folder.
    pub(crate) fn toggle_second_pane(&self) {
        if self.dual.get() {
            self.hide_second_pane();
            return;
        }
        let start = self
            .active_page()
            .map(|page| page.path.borrow().clone())
            .unwrap_or_else(home_dir);
        self.show_second_pane();
        if self.pages2.borrow().is_empty() {
            self.add_tab_to(start, true);
        } else {
            self.on_page_switch_pane(true);
        }
    }

    pub(crate) fn open_path(&self, path: &Path, new_tab: bool) {
        let path = resolve_path(path);
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {
                if new_tab || self.active_page().is_none() {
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

    pub(crate) fn add_tab(&self, path: PathBuf) {
        self.add_tab_to(path, false);
    }

    pub(crate) fn add_tab_to(&self, path: PathBuf, second: bool) {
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
        page.pane2.set(second);
        let index = if second {
            self.pages2.borrow().len()
        } else {
            self.pages.borrow().len()
        };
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

        if second {
            self.notebook2.append_page(&page.root, Some(&tab_label));
        } else {
            self.notebook.append_page(&page.root, Some(&tab_label));
        }
        page.root.show_all();
        // GtkStack drops the pre-map visible-child selection when the page
        // is first shown, so re-apply now that the stack is realized.
        page.apply_view_mode();
        if second {
            self.pages2.borrow_mut().push(page.clone());
            self.notebook2.set_current_page(Some(index as u32));
            self.notebook2.set_tab_reorderable(&page.root, true);
            self.notebook2.set_show_tabs(
                self.state.config.borrow().show_tabs || self.pages2.borrow().len() > 1,
            );
        } else {
            self.pages.borrow_mut().push(page.clone());
            self.notebook.set_current_page(Some(index as u32));
            self.notebook.set_tab_reorderable(&page.root, true);
            self.notebook.set_show_tabs(
                self.state.config.borrow().show_tabs || self.pages.borrow().len() > 1,
            );
        }

        let this = self.clone();
        let page_for_close = page.clone();
        close.connect_clicked(move |_| {
            this.close_page(&page_for_close);
        });

        page.navigate_to(path, true);
        self.on_page_switch_pane(second);
    }

    pub(crate) fn close_page(&self, page: &BrowserPage) {
        let second = page.pane2.get();
        let index = if second {
            self.pages2
                .borrow()
                .iter()
                .position(|candidate| candidate.root == page.root)
        } else {
            self.pages
                .borrow()
                .iter()
                .position(|candidate| candidate.root == page.root)
        };
        let Some(index) = index else { return };
        page.cancel_scan();
        page.generation.set(page.generation.get().wrapping_add(1));
        if second {
            self.pages2.borrow_mut().remove(index);
            self.notebook2.remove_page(Some(index as u32));
            self.notebook2.set_show_tabs(
                self.state.config.borrow().show_tabs || self.pages2.borrow().len() > 1,
            );
            if self.pages2.borrow().is_empty() {
                // Last second-pane tab closed: collapse back to one pane.
                self.dual.set(false);
                self.notebook2.set_visible(false);
            }
        } else {
            self.pages.borrow_mut().remove(index);
            self.notebook.remove_page(Some(index as u32));
            self.notebook.set_show_tabs(
                self.state.config.borrow().show_tabs || self.pages.borrow().len() > 1,
            );
        }
        if self.pages.borrow().is_empty() && self.pages2.borrow().is_empty() {
            self.window.close();
        } else {
            self.on_page_switch_pane(self.active_second.get());
        }
    }

    pub(crate) fn on_page_switch_pane(&self, second: bool) {
        let second = second && self.dual.get() && !self.pages2.borrow().is_empty();
        self.active_second.set(second);
        let (current, pages, pages2) = if second {
            (
                self.notebook2.current_page().unwrap_or(0) as usize,
                self.pages.borrow(),
                self.pages2.borrow(),
            )
        } else {
            (
                self.notebook.current_page().unwrap_or(0) as usize,
                self.pages.borrow(),
                self.pages2.borrow(),
            )
        };
        for (index, page) in pages.iter().enumerate() {
            page.is_active.set(!second && index == current);
        }
        for (index, page) in pages2.iter().enumerate() {
            page.is_active.set(second && index == current);
            if second && index == current {
                page.sync_location();
                page.show_status();
                page.update_title();
            }
        }
        if !second {
            if let Some(page) = pages.get(current) {
                page.sync_location();
                page.show_status();
                page.update_title();
            }
        }
        drop(pages);
        drop(pages2);
        self.sync_sidebar_selection();
        self.update_navigation_buttons();
        self.apply_config_visibility();
    }

    pub(crate) fn update_navigation_buttons(&self) {
        let Some(page) = self.active_page() else {
            self.back.set_sensitive(false);
            self.forward.set_sensitive(false);
            self.up.set_sensitive(false);
            return;
        };
        let history = page.history.borrow();
        let index = page.history_index.get();
        let current = page.path.borrow();
        let (back, forward, up) = nav_sensitivity(index, history.len(), &current);
        self.back.set_sensitive(back);
        self.forward.set_sensitive(forward);
        self.up.set_sensitive(up);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn history_push_appends_and_dedups_current() {
        let mut history = vec![];
        let mut index = 0;
        history_push(&mut history, &mut index, PathBuf::from("/a"));
        history_push(&mut history, &mut index, PathBuf::from("/b"));
        history_push(&mut history, &mut index, PathBuf::from("/b"));
        assert_eq!(history, paths(&["/a", "/b"]));
        assert_eq!(index, 1);
    }

    #[test]
    fn history_push_truncates_forward_entries() {
        let mut history = paths(&["/a", "/b", "/c"]);
        let mut index = 0;
        history_push(&mut history, &mut index, PathBuf::from("/d"));
        assert_eq!(history, paths(&["/a", "/d"]));
        assert_eq!(index, 1);
    }

    #[test]
    fn nav_sensitivity_tracks_history_position() {
        // Single entry: neither direction available, Up available below /.
        assert_eq!(
            nav_sensitivity(0, 1, Path::new("/home/user")),
            (false, false, true)
        );
        // End of a longer history: Back only.
        assert_eq!(
            nav_sensitivity(2, 3, Path::new("/home/user/docs")),
            (true, false, true)
        );
        // Middle: both directions.
        assert_eq!(
            nav_sensitivity(1, 3, Path::new("/home/user/docs")),
            (true, true, true)
        );
        // At the root nothing is available.
        assert_eq!(nav_sensitivity(0, 1, Path::new("/")), (false, false, false));
    }

    #[test]
    fn history_step_respects_bounds() {
        let history = paths(&["/a", "/b"]);
        assert_eq!(history_step(&history, 0, -1), None);
        assert_eq!(history_step(&history, 1, 1), None);
        assert_eq!(history_step(&history, 0, 1), Some((1, PathBuf::from("/b"))));
        assert_eq!(
            history_step(&history, 1, -1),
            Some((0, PathBuf::from("/a")))
        );
    }
}
