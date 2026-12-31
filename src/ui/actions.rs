//! User actions: file operations, menus, launching apps/terminals, clipboard.

use super::*;
use crate::i18n::{translate as tr, translate_args as trf};

/// Split a name for rename editing into the editable stem and the
/// extension that rename preserves. Directories are edited whole
/// (a folder called `my.folder` keeps its dots); files expose only
/// their final extension (`archive.tar.gz` -> stem `archive.tar`,
/// extension `gz`), matching `Path::file_stem`/`extension` semantics
/// including dotfiles like `.bashrc` (no extension).
pub(super) fn rename_split(source: &Path) -> (String, Option<String>) {
    let file_name = source
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let is_dir = fs::symlink_metadata(source)
        .map(|meta| meta.is_dir() && !meta.file_type().is_symlink())
        .unwrap_or(false);
    if is_dir {
        return (file_name, None);
    }
    match (source.file_stem(), source.extension()) {
        (Some(stem), Some(ext)) => (
            stem.to_string_lossy().into_owned(),
            Some(ext.to_string_lossy().into_owned()),
        ),
        _ => (file_name, None),
    }
}

/// A single file name typed by the user, never a path.
pub(super) fn valid_name(typed: &str) -> Option<&str> {
    let typed = typed.trim();
    let path_like = typed.contains('/') || typed.contains('\0');
    (!typed.is_empty() && typed != "." && typed != ".." && !path_like).then_some(typed)
}

/// Build the rename destination from the text typed in the rename
/// dialog (the stem only). The original extension is re-attached
/// unless the typed name already ends with it (case-insensitive), so
/// both `summary` and `summary.pdf` yield `summary.pdf`. Returns
/// `None` for empty or path-like names.
pub(super) fn rename_destination(source: &Path, typed: &str) -> Option<PathBuf> {
    let typed = valid_name(typed)?;
    let (stem, extension) = rename_split(source);
    // Unchanged text means no rename, even when the shown stem is only an
    // approximation of a name that is not valid UTF-8.
    if typed == stem.trim() {
        return Some(source.to_path_buf());
    }
    let name = match extension {
        Some(ext) if !ext.is_empty() => {
            let suffix = format!(".{ext}");
            if typed
                .to_ascii_lowercase()
                .ends_with(&suffix.to_ascii_lowercase())
            {
                typed.to_owned()
            } else {
                format!("{typed}{suffix}")
            }
        }
        _ => typed.to_owned(),
    };
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    let mut name = std::ffi::OsString::from(name);
    // An extension that is not UTF-8 is re-attached byte for byte.
    if let Some(raw) = source.extension().filter(|raw| raw.to_str().is_none()) {
        if !source.is_dir() {
            name = typed.into();
            name.push(".");
            name.push(raw);
        }
    }
    Some(source.with_file_name(name))
}

impl MainWindow {
    pub(super) fn copy_selection(&self) {
        if let Some((page, paths)) = self.selected_page() {
            if !paths.is_empty() {
                self.state.clipboard.borrow_mut().paths = paths.clone();
                self.state.clipboard.borrow_mut().cut = false;
                set_clipboard_paths(&paths);
                page.set_status(&format!("Copied {} item(s)", paths.len()));
            }
        }
    }

    /// Copy the selected paths (or the open folder when nothing is selected)
    /// as plain text, or as URIs when `as_uri` is set.
    pub(super) fn copy_selection_paths(&self, as_uri: bool) {
        let Some(page) = self.active_page() else {
            return;
        };
        let mut paths = page.selected_paths();
        if paths.is_empty() {
            paths = vec![page.path.borrow().clone()];
        }
        page.copy_paths_to_clipboard(&paths, as_uri);
    }

    pub(super) fn cut_selection(&self) {
        if let Some((page, paths)) = self.selected_page() {
            if !paths.is_empty() && !page.in_listing() {
                self.state.clipboard.borrow_mut().paths = paths.clone();
                self.state.clipboard.borrow_mut().cut = true;
                set_clipboard_paths(&paths);
                page.set_status(&format!("Cut {} item(s)", paths.len()));
            }
        }
    }

    pub(super) fn paste_selection(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        let destination = page.path.borrow().clone();
        self.paste_into(page, destination);
    }

    /// Paste into an explicit folder, so a right-click on a directory can
    /// target that directory instead of the currently open one.
    pub(super) fn paste_into(&self, page: BrowserPage, destination: PathBuf) {
        if !destination.is_dir() {
            page.set_status(&format!("{} is not a folder", destination.display()));
            return;
        }
        let mut clipboard = self.state.clipboard.borrow().clone();
        if clipboard.paths.is_empty() {
            let clipboard_widget = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
            if let Some(text) = clipboard_widget.wait_for_text() {
                clipboard.paths = text
                    .lines()
                    .filter_map(|line| bookmarks::uri_to_path(line.trim()))
                    .collect();
                clipboard.cut = false;
            }
        }
        if clipboard.paths.is_empty() {
            page.set_status("Clipboard is empty");
            return;
        }

        // The same planning and conflict prompt as drag-and-drop: nothing
        // is replaced without asking.
        let cut = clipboard.cut;
        if page.transfer_paths_to(destination, clipboard.paths, !cut) && cut {
            self.state.clipboard.borrow_mut().paths.clear();
        }
    }

    pub(super) fn delete_selection(&self, permanent: bool) {
        let Some((page, paths)) = self.selected_page() else {
            return;
        };
        if paths.is_empty() || page.in_listing() {
            return;
        }
        let in_trash = page.in_trash();
        let confirm = self.state.config.borrow().confirm_delete;
        if confirm {
            let count = paths.len();
            let confirmed = if permanent || in_trash {
                crate::dialogs::confirm_dialog(
                    &self.window,
                    &trf("Permanently delete {} item(s)?", &[&count]),
                    tr("This cannot be undone."),
                    tr("Delete"),
                    true,
                )
            } else {
                crate::dialogs::confirm_dialog(
                    &self.window,
                    &trf("Move {} item(s) to Trash?", &[&count]),
                    tr("You can restore them from the Trash."),
                    tr("Move to Trash"),
                    false,
                )
            };
            if !confirmed {
                return;
            }
        }
        let use_trash = self.state.config.borrow().use_trash && !permanent && !in_trash;
        page.spawn_operation(
            if use_trash {
                "Moving to Trash…"
            } else {
                "Deleting…"
            },
            move || {
                let context = TrashContext::default();
                let mut count = 0usize;
                if in_trash {
                    let entries = context.list().map_err(|error| error.to_string())?;
                    for path in paths {
                        let entry = entries
                            .iter()
                            .find(|entry| entry.trash_path == path)
                            .ok_or_else(|| format!("{} is not a Trash entry", path.display()))?;
                        context
                            .remove_permanently(entry)
                            .map_err(|error| error.to_string())?;
                        count += 1;
                    }
                } else {
                    for path in paths {
                        if use_trash {
                            context.trash(&path).map_err(|error| error.to_string())?;
                        } else {
                            ops::remove_path(&path).map_err(|error| error.to_string())?;
                        }
                        count += 1;
                    }
                }
                Ok(format!("{} item(s) deleted", count))
            },
        );
    }

    pub(super) fn restore_selection(&self) {
        let Some((page, paths)) = self.selected_page() else {
            return;
        };
        if paths.is_empty() || !page.in_trash() {
            return;
        }
        page.spawn_operation("Restoring…", move || {
            let context = TrashContext::default();
            let entries = context.list().map_err(|error| error.to_string())?;
            let mut count = 0usize;
            for path in paths {
                let entry = entries
                    .iter()
                    .find(|entry| entry.trash_path == path)
                    .ok_or_else(|| format!("{} is not a Trash entry", path.display()))?;
                context.restore(entry).map_err(|error| error.to_string())?;
                count += 1;
            }
            Ok(format!("{count} item(s) restored"))
        });
    }

    pub(super) fn duplicate_selection(&self) {
        let Some((page, paths)) = self.selected_page() else {
            return;
        };
        if page.in_listing() || page.in_trash() {
            return;
        }
        page.duplicate_paths(paths);
    }

    pub(super) fn rename_selection(&self) {
        let Some((page, paths)) = self.selected_page() else {
            return;
        };
        if page.in_listing() {
            return;
        }
        if paths.len() > 1 {
            if let Some(renames) = crate::dialogs::ask_batch_rename(&self.window, &paths) {
                page.spawn_operation("Renaming…", move || {
                    crate::batch_rename::apply(&renames).map_err(|error| error.to_string())?;
                    Ok(format!("{} item(s) renamed", renames.len()))
                });
            }
            return;
        }
        let Some(source) = paths.into_iter().next() else {
            page.set_status("Select one item to rename");
            return;
        };
        // Edit only the stem; the extension is preserved by
        // rename_destination, so renaming cannot mangle ".pdf" etc.
        let (stem, _) = rename_split(&source);
        let Some(name) =
            crate::dialogs::ask_text(&self.window, tr("Rename"), tr("New name:"), &stem)
        else {
            return;
        };
        let Some(destination) = rename_destination(&source, &name) else {
            crate::dialogs::show_error(Some(&self.window), tr("Invalid name."));
            return;
        };
        if destination == source {
            return;
        }
        if destination.exists() {
            crate::dialogs::show_error(
                Some(&self.window),
                tr("A file with that name already exists."),
            );
            return;
        }
        match ops::rename_path(&source, &destination) {
            Ok(()) => page.reload(),
            Err(error) => {
                crate::dialogs::show_error(Some(&self.window), &format!("Rename failed: {error}"))
            }
        }
    }

    pub(super) fn new_folder(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        if is_virtual_path(&page.path.borrow()) {
            return;
        }
        let Some(name) = crate::dialogs::ask_text(
            &self.window,
            tr("New Folder"),
            tr("Folder name:"),
            tr("New Folder"),
        ) else {
            return;
        };
        let Some(name) = valid_name(&name) else {
            crate::dialogs::show_error(Some(&self.window), tr("Invalid name."));
            return;
        };
        let path = page.path.borrow().join(name);
        match fs::create_dir(&path) {
            Ok(()) => page.reload(),
            Err(error) => crate::dialogs::show_error(
                Some(&self.window),
                &format!("Cannot create folder: {error}"),
            ),
        }
    }

    pub(super) fn new_file(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        if is_virtual_path(&page.path.borrow()) {
            return;
        }
        let Some(name) = crate::dialogs::ask_text(
            &self.window,
            tr("New File"),
            tr("File name:"),
            tr("New File"),
        ) else {
            return;
        };
        let Some(name) = valid_name(&name) else {
            crate::dialogs::show_error(Some(&self.window), tr("Invalid name."));
            return;
        };
        let path = page.path.borrow().join(name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => page.reload(),
            Err(error) => crate::dialogs::show_error(
                Some(&self.window),
                &format!("Cannot create file: {error}"),
            ),
        }
    }

    /// Spawn a terminal emulator in the active folder.
    pub(super) fn open_in_terminal(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        let path = page.path.borrow().clone();
        if is_virtual_path(&path) {
            return;
        }

        let mut candidates: Vec<(OsString, Vec<OsString>)> = Vec::new();
        let configured = self.state.config.borrow().terminal_command.clone();
        if let Some(candidate) = terminal_command_candidate(&configured, &path) {
            candidates.push(candidate);
        }
        if let Some(terminal) = env::var_os("TERMINAL") {
            if !terminal.is_empty() {
                candidates.push((terminal, Vec::new()));
            }
        }
        let with_equals = |prefix: &str| {
            let mut arg = OsString::from(prefix);
            arg.push(&path);
            vec![arg]
        };
        let separate = |prefix: &str| vec![OsString::from(prefix), path.as_os_str().to_os_string()];
        // st-family starts its shell in $HOME; wrap with -e sh that cd's first.
        let st_like = |program: &'static str| {
            (
                OsString::from(program),
                vec![
                    OsString::from("-e"),
                    OsString::from("sh"),
                    OsString::from("-c"),
                    // Not exec: kill our parent st-rust afterwards; it
                    // stays open after its command exits (unlike st).
                    OsString::from(
                        "cd -- \"$1\"; \"${SHELL:-sh}\"; kill -TERM \"$PPID\" 2>/dev/null",
                    ),
                    OsString::from("sh"),
                    path.as_os_str().to_os_string(),
                ],
            )
        };
        candidates.extend([
            ("x-terminal-emulator".into(), Vec::new()),
            ("gnome-terminal".into(), with_equals("--working-directory=")),
            ("konsole".into(), separate("--workdir")),
            ("xfce4-terminal".into(), with_equals("--working-directory=")),
            ("mate-terminal".into(), with_equals("--working-directory=")),
            ("lxterminal".into(), with_equals("--working-directory=")),
            ("tilix".into(), with_equals("--working-directory=")),
            ("alacritty".into(), separate("--working-directory")),
            ("kitty".into(), separate("--directory")),
            ("foot".into(), with_equals("--working-directory=")),
            (
                "wezterm".into(),
                vec![
                    OsString::from("start"),
                    OsString::from("--cwd"),
                    path.as_os_str().to_os_string(),
                ],
            ),
            st_like("st-rust"),
            st_like("st"),
            ("urxvt".into(), Vec::new()),
            ("terminator".into(), Vec::new()),
            ("xterm".into(), Vec::new()),
        ]);

        for (program, args) in candidates {
            let mut command = std::process::Command::new(&program);
            command.args(&args).current_dir(&path);
            match spawn_reaping(&mut command) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    crate::dialogs::show_error(
                        Some(&self.window),
                        &format!("Cannot open terminal: {error}"),
                    );
                    return;
                }
            }
        }
        crate::dialogs::show_error(Some(&self.window), "No terminal emulator was found.");
    }

    pub(super) fn open_selection(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        for path in page.selected_paths() {
            if path.is_dir() {
                page.navigate_to(path, true);
            } else {
                launch_path(Some(&self.window), &path);
            }
        }
    }

    pub(super) fn open_selection_in_new_tab(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        for path in page.selected_paths() {
            if path.is_dir() {
                self.add_tab(path);
            } else {
                launch_path(Some(&self.window), &path);
            }
        }
    }

    pub(super) fn open_selection_in_new_window(&self) {
        let Some(page) = self.active_page() else {
            return;
        };
        let paths = page.selected_paths();
        if !paths.is_empty() {
            self.state.open_paths(paths, true);
        }
    }

    pub(super) fn empty_trash(&self) {
        // Snapshot before confirming: the empty must delete only what
        // was in the trash when the user was asked, never items trashed
        // while the dialog (or the deletion) is in progress.
        let context = TrashContext::default();
        let snapshot = match context.snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                crate::dialogs::show_error(
                    Some(&self.window),
                    &format!("Cannot empty Trash: {error}"),
                );
                return;
            }
        };
        if !crate::dialogs::confirm_dialog(
            &self.window,
            tr("Empty the Trash?"),
            tr("Everything in it is deleted permanently."),
            tr("Empty Trash"),
            true,
        ) {
            return;
        }
        match context.empty_snapshot(&snapshot) {
            Ok(()) => {
                if let Some(page) = self.active_page() {
                    page.reload();
                    page.set_status("Trash emptied");
                }
                self.rebuild_sidebar();
            }
            Err(error) => crate::dialogs::show_error(
                Some(&self.window),
                &format!("Cannot empty Trash: {error}"),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_preserves_extension() {
        let source = Path::new("/tmp/report.pdf");
        assert_eq!(
            rename_split(source),
            ("report".to_owned(), Some("pdf".to_owned()))
        );
        assert_eq!(
            rename_destination(source, "summary").unwrap(),
            PathBuf::from("/tmp/summary.pdf")
        );
        // Typing the full name (with extension) does not double it.
        assert_eq!(
            rename_destination(source, "summary.pdf").unwrap(),
            PathBuf::from("/tmp/summary.pdf")
        );
        assert_eq!(
            rename_destination(source, "summary.PDF").unwrap(),
            PathBuf::from("/tmp/summary.PDF")
        );
        assert_eq!(
            rename_destination(source, "  padded  ").unwrap(),
            PathBuf::from("/tmp/padded.pdf")
        );
    }

    #[test]
    fn rename_splits_only_the_last_extension() {
        let source = Path::new("/tmp/archive.tar.gz");
        assert_eq!(
            rename_split(source),
            ("archive.tar".to_owned(), Some("gz".to_owned()))
        );
        assert_eq!(
            rename_destination(source, "backup").unwrap(),
            PathBuf::from("/tmp/backup.gz")
        );
    }

    #[test]
    fn rename_without_extension_and_dotfiles() {
        assert_eq!(
            rename_destination(Path::new("/tmp/README"), "docs").unwrap(),
            PathBuf::from("/tmp/docs")
        );
        let dotfile = Path::new("/tmp/.bashrc");
        assert_eq!(rename_split(dotfile), (".bashrc".to_owned(), None));
        assert_eq!(
            rename_destination(dotfile, ".zshrc").unwrap(),
            PathBuf::from("/tmp/.zshrc")
        );
    }

    #[test]
    fn rename_directory_edits_the_whole_name() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("folnix-rename-dir-{}-{stamp}", std::process::id()));
        fs::create_dir_all(dir.join("my.folder")).unwrap();
        let source = dir.join("my.folder");
        assert_eq!(rename_split(&source), ("my.folder".to_owned(), None));
        assert_eq!(
            rename_destination(&source, "your.folder").unwrap(),
            dir.join("your.folder")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rename_rejects_invalid_names() {
        let source = Path::new("/tmp/report.pdf");
        for invalid in ["", "   ", ".", "..", "a/b", "a\0b"] {
            assert_eq!(rename_destination(source, invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn typed_names_are_never_paths_and_odd_bytes_survive() {
        use std::os::unix::ffi::OsStrExt;
        for bad in ["", " ", ".", "..", "../x", "a/b", "/etc/x"] {
            assert_eq!(valid_name(bad), None, "{bad:?}");
        }
        let raw = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/caf\xe9.txt"));
        let (stem, _) = rename_split(raw);
        assert_eq!(rename_destination(raw, &stem).unwrap(), raw);
    }
}
