//! Live directory watching and incremental entry updates for a tab.

use super::*;

/// Where an upserted entry belongs in the sorted entry list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UpsertPlan {
    Insert(usize),
    Replace(usize),
    Move { from: usize, to: usize },
}

/// Pure core of `insert_or_update_entry`: decide insert/replace/move from
/// the current entries alone, so the policy is testable without widgets.
pub(super) fn plan_upsert(
    entries: &[FileEntry],
    entry: &FileEntry,
    sort: SortOptions,
) -> UpsertPlan {
    match entries
        .iter()
        .position(|existing| existing.path == entry.path)
    {
        None => UpsertPlan::Insert(insertion_index(entries, entry, sort, None)),
        Some(old) => {
            let new = insertion_index(entries, entry, sort, Some(old));
            if new == old {
                UpsertPlan::Replace(old)
            } else {
                UpsertPlan::Move { from: old, to: new }
            }
        }
    }
}

/// Pure core of `remove_entry_at` on the data side: remove the entry,
/// drop its index entry, and re-index everything after it.
pub(super) fn remove_at(
    entries: &mut Vec<FileEntry>,
    index: &mut HashMap<PathBuf, usize>,
    at: usize,
) -> Option<PathBuf> {
    if at >= entries.len() {
        return None;
    }
    let removed = entries.remove(at).path;
    index.remove(&removed);
    rebuild_index_from(entries, index, at);
    Some(removed)
}

/// Rebuild index positions for entries from `start` onwards.
pub(super) fn rebuild_index_from(
    entries: &[FileEntry],
    index: &mut HashMap<PathBuf, usize>,
    start: usize,
) {
    for (position, entry) in entries.iter().enumerate().skip(start) {
        index.insert(entry.path.clone(), position);
    }
}

impl BrowserPage {
    pub(crate) fn stop_directory_watch(&self) {
        *self.dir_monitor.borrow_mut() = None;
        self.reload_pending.set(false);
        self.monitor_batch.borrow_mut().clear();
        self.monitor_full.set(false);
    }

    pub(crate) fn watch_directory(&self, directory: &Path) {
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
            if this.closed.get() {
                return;
            }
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
    pub(crate) fn process_monitor_batch(&self) {
        if self.closed.get() {
            return;
        }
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
    pub(crate) fn upsert_entry(&self, path: &Path) {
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

    pub(crate) fn insert_or_update_entry(&self, entry: FileEntry) {
        let plan = plan_upsert(&self.entries.borrow(), &entry, self.sort.get());
        match plan {
            UpsertPlan::Insert(index) => self.insert_entry_at(entry, index),
            UpsertPlan::Replace(index) => {
                self.entries.borrow_mut()[index] = entry.clone();
                self.update_row(&entry, index);
            }
            UpsertPlan::Move { from, to } => {
                // Preserve selection across the move (live-update path).
                let was_selected = self.entry_is_selected(from);
                self.remove_entry_at(from);
                self.insert_entry_at(entry, to);
                if was_selected {
                    self.select_entry_at(to);
                }
            }
        }
    }

    pub(crate) fn insert_entry_at(&self, entry: FileEntry, index: usize) {
        self.entries.borrow_mut().insert(index, entry.clone());
        self.rebuild_entry_index_from(index);
        self.insert_row(&entry, index);
    }

    pub(crate) fn remove_entry(&self, path: &Path) {
        // End the index borrow before mutating it in remove_entry_at;
        // holding it across the call panics (RefCell already borrowed).
        let index = self.entry_index.borrow().get(path).copied();
        if let Some(index) = index {
            self.remove_entry_at(index);
        }
    }

    pub(crate) fn remove_entry_at(&self, index: usize) {
        let removed = {
            let mut entries = self.entries.borrow_mut();
            let mut positions = self.entry_index.borrow_mut();
            remove_at(&mut entries, &mut positions, index)
        };
        if removed.is_none() {
            return;
        }
        if let Some(iter) = row_iter(&self.icon_store, index) {
            self.icon_store.remove(&iter);
        }
        if let Some(iter) = row_iter(&self.list_store, index) {
            self.list_store.remove(&iter);
        }
    }

    pub(crate) fn rebuild_entry_index_from(&self, start: usize) {
        let entries = self.entries.borrow();
        let mut index = self.entry_index.borrow_mut();
        rebuild_index_from(&entries, &mut index, start);
    }

    pub(crate) fn entry_is_selected(&self, index: usize) -> bool {
        let wanted = index as i32;
        self.icon_view
            .selected_items()
            .iter()
            .any(|path| path.indices().first() == Some(&wanted))
            || self
                .list_selection()
                .iter()
                .any(|path| path.indices().first() == Some(&wanted))
    }

    pub(crate) fn select_entry_at(&self, index: usize) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, size: u64) -> FileEntry {
        FileEntry {
            path: PathBuf::from(format!("/x/{name}")),
            name: name.into(),
            kind: EntryKind::File,
            is_directory: false,
            is_hidden: false,
            size,
            modified: None,
            readonly: false,
        }
    }

    fn by_size() -> SortOptions {
        SortOptions {
            field: SortField::Size,
            ascending: true,
            directories_first: false,
        }
    }

    #[test]
    fn plan_upsert_inserts_in_sorted_position() {
        let entries = vec![entry("a.txt", 10), entry("c.txt", 30)];
        let plan = plan_upsert(&entries, &entry("b.txt", 20), by_size());
        assert_eq!(plan, UpsertPlan::Insert(1));
    }

    #[test]
    fn plan_upsert_replaces_when_position_unchanged() {
        let entries = vec![entry("a.txt", 10), entry("b.txt", 20)];
        let mut updated = entry("a.txt", 15);
        updated.size = 15;
        assert_eq!(
            plan_upsert(&entries, &updated, by_size()),
            UpsertPlan::Replace(0)
        );
    }

    #[test]
    fn plan_upsert_moves_when_sort_key_changes() {
        let entries = vec![entry("a.txt", 10), entry("b.txt", 20), entry("c.txt", 30)];
        // a.txt grows past both neighbours: live update must move it.
        assert_eq!(
            plan_upsert(&entries, &entry("a.txt", 99), by_size()),
            UpsertPlan::Move { from: 0, to: 2 }
        );
    }

    #[test]
    fn remove_at_rebuilds_following_index() {
        let mut entries = vec![entry("a.txt", 1), entry("b.txt", 2), entry("c.txt", 3)];
        let mut index: HashMap<PathBuf, usize> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.path.clone(), i))
            .collect();
        let removed = remove_at(&mut entries, &mut index, 0).unwrap();
        assert_eq!(removed, PathBuf::from("/x/a.txt"));
        assert_eq!(entries.len(), 2);
        assert_eq!(index.get(&PathBuf::from("/x/b.txt")), Some(&0));
        assert_eq!(index.get(&PathBuf::from("/x/c.txt")), Some(&1));
        assert!(!index.contains_key(&PathBuf::from("/x/a.txt")));
        assert_eq!(remove_at(&mut entries, &mut index, 99), None);
    }

    #[test]
    fn rebuild_index_from_only_touches_suffix() {
        let entries = vec![entry("a.txt", 1), entry("b.txt", 2)];
        let mut index = HashMap::from([(PathBuf::from("/x/a.txt"), 42usize)]);
        rebuild_index_from(&entries, &mut index, 1);
        assert_eq!(index.get(&PathBuf::from("/x/a.txt")), Some(&42));
        assert_eq!(index.get(&PathBuf::from("/x/b.txt")), Some(&1));
    }
}
