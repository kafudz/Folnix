//! User actions: file operations, menus, launching apps/terminals, clipboard.

use super::*;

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

/// Build the rename destination from the text typed in the rename
/// dialog (the stem only). The original extension is re-attached
/// unless the typed name already ends with it (case-insensitive), so
/// both `summary` and `summary.pdf` yield `summary.pdf`. Returns
/// `None` for empty or path-like names.
pub(super) fn rename_destination(source: &Path, typed: &str) -> Option<PathBuf> {
    let typed = typed.trim();
    if typed.is_empty()
        || typed == "."
        || typed == ".."
        || typed.contains('/')
        || typed.contains('\0')
    {
        return None;
    }
    let (_, extension) = rename_split(source);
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
    Some(source.with_file_name(name))
}

impl MainWindow {
    pub(super) fn copy_selection(&self) {
        if let Some((page, paths)) = self.selected_page() {
            if !paths.is_empty() {
                self.state.clipboard.borrow_mut().paths = paths.clone();
                self.state.clipboard.borrow_mut().cut = false;
                set_clipboard_paths(&page.window, &paths);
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
            if !paths.is_empty() {
                self.state.clipboard.borrow_mut().paths = paths.clone();
                self.state.clipboard.borrow_mut().cut = true;
                set_clipboard_paths(&page.window, &paths);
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

        let paths = clipboard.paths;
        let cut = clipboard.cut;
        if cut {
            self.state.clipboard.borrow_mut().paths.clear();
        }
        let total_bytes: u64 = paths
            .iter()
            .filter(|source| source.parent() != Some(destination.as_path()))
            .map(|source| crate::format::transfer_source_bytes(source))
            .sum();
        page.spawn_operation_with_progress(
            if cut { "Moving" } else { "Copying" },
            move |progress| {
                let mut done = 0u64;
                let mut copied = 0usize;
                for source in paths {
                    if source.parent() == Some(destination.as_path()) {
                        continue;
                    }
                    let name = source
                        .file_name()
                        .ok_or_else(|| format!("{} has no file name", source.display()))?;
                    let display = name.to_string_lossy().into_owned();
                    progress(done, Some(total_bytes), &display);
                    let candidate = destination.join(name);
                    if cut {
                        ops::move_path_with_progress(
                            &source,
                            &candidate,
                            ExistingTarget::Replace,
                            &mut |bytes| {
                                done += bytes;
                                progress(done, Some(total_bytes), &display);
                            },
                        )
                        .map_err(|error| error.to_string())?;
                    } else {
                        ops::copy_path_with_progress(
                            &source,
                            &candidate,
                            ExistingTarget::Replace,
                            &mut |bytes| {
                                done += bytes;
                                progress(done, Some(total_bytes), &display);
                            },
                        )
                        .map_err(|error| error.to_string())?;
                    }
                    copied += 1;
                }
                Ok(format!("{} item(s) pasted", copied))
            },
        );
    }

    pub(super) fn delete_selection(&self, permanent: bool) {
        let Some((page, paths)) = self.selected_page() else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        let in_trash = page.in_trash();
        let confirm = self.state.config.borrow().confirm_delete;
        if confirm {
            let message = if permanent || in_trash {
                format!(
                    "Permanently delete {} item(s)? This cannot be undone.",
                    paths.len()
                )
            } else {
                format!("Move {} item(s) to Trash?", paths.len())
            };
            if !crate::dialogs::confirm_dialog(&self.window, &message) {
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

    pub(super) fn rename_selection(&self) {
        let Some((page, paths)) = self.selected_page() else {
            return;
        };
        if paths.len() != 1 {
            page.set_status("Select one item to rename");
            return;
        }
        let Some(source) = paths.into_iter().next() else {
            page.set_status("Select one item to rename");
            return;
        };
        // Edit only the stem; the extension is preserved by
        // rename_destination, so renaming cannot mangle ".pdf" etc.
        let (stem, _) = rename_split(&source);
        let Some(name) = crate::dialogs::ask_text(&self.window, "Rename", "New name:", &stem)
        else {
            return;
        };
        let Some(destination) = rename_destination(&source, &name) else {
            crate::dialogs::show_error(Some(&self.window), "Invalid name.");
            return;
        };
        if destination == source {
            return;
        }
        if destination.exists() {
            crate::dialogs::show_error(Some(&self.window), "A file with that name already exists.");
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
        let Some(name) =
            crate::dialogs::ask_text(&self.window, "New Folder", "Folder name:", "New Folder")
        else {
            return;
        };
        if name.trim().is_empty() {
            return;
        }
        let path = page.path.borrow().join(name.trim());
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
        let Some(name) =
            crate::dialogs::ask_text(&self.window, "New File", "File name:", "New File")
        else {
            return;
        };
        if name.trim().is_empty() {
            return;
        }
        let path = page.path.borrow().join(name.trim());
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
        if !crate::dialogs::confirm_dialog(&self.window, "Empty the Trash permanently?") {
            return;
        }
        match TrashContext::default().empty() {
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

pub(super) fn toolbar_button(icon: &str, tooltip: &str) -> Button {
    let button = Button::from_icon_name(Some(icon), IconSize::Button);
    button.set_relief(ReliefStyle::None);
    button.set_focus_on_click(false);
    button.set_tooltip_text(Some(crate::i18n::translate(tooltip)));
    button.style_context().add_class("flat");
    button
}

pub(super) fn menu_item(label: &str, accelerator: &str) -> gtk::MenuItem {
    let item = gtk::MenuItem::with_label(crate::i18n::translate(label));
    if !accelerator.is_empty() {
        item.set_tooltip_text(Some(accelerator));
    }
    item
}

/// "Copy Path" submenu: plain paths for a terminal, or URIs. With `fixed`
/// set the given path is copied; otherwise the page's current selection is.
/// "Open With" submenu for a file: the default application first, then
/// every shown app that supports the file's MIME type, then the system
/// application chooser.
/// Mount operation that answers GVFS credential prompts with a dialog
/// (passwords, and host-key/confirmation questions via ask-question).
pub(super) fn remote_mount_operation(parent: &ApplicationWindow) -> gio::MountOperation {
    let op = gio::MountOperation::new();
    let window = parent.clone();
    op.connect_ask_password(move |op, message, default_user, default_domain, _flags| {
        // Host-key verification (SSH) also arrives here with no usable
        // credentials: show the message and let the user confirm/abort
        // rather than a username/password form.
        let lower = message.to_lowercase();
        let confirm_only = lower.contains("fingerprint")
            || lower.contains("known host")
            || lower.contains("authenticity");
        let dialog = gtk::Dialog::with_buttons(
            Some(if confirm_only {
                "Confirm connection"
            } else {
                "Authentication required"
            }),
            Some(&window),
            DialogFlags::MODAL,
            &[
                ("Cancel", ResponseType::Cancel),
                (
                    if confirm_only { "Continue" } else { "Connect" },
                    ResponseType::Ok,
                ),
            ],
        );
        dialog.set_default_size(420, 160);
        let content = dialog.content_area();
        content.set_spacing(6);
        content.set_margin(12);

        if !message.is_empty() {
            let label = Label::new(Some(message));
            label.set_halign(Align::Start);
            label.set_line_wrap(true);
            label.set_selectable(true);
            content.add(&label);
        }
        let user_entry = Entry::new();
        user_entry.set_text(default_user);
        user_entry.set_placeholder_text(Some("Username"));
        let pass_entry = Entry::new();
        pass_entry.set_placeholder_text(Some("Password"));
        pass_entry.set_visibility(false);
        pass_entry.set_activates_default(true);
        let domain_entry = Entry::new();
        domain_entry.set_text(default_domain);
        domain_entry.set_placeholder_text(Some("Domain"));
        if !confirm_only {
            content.add(&user_entry);
            content.add(&pass_entry);
            if !default_domain.is_empty() {
                content.add(&domain_entry);
            }
        }
        dialog.show_all();
        dialog.set_default_response(ResponseType::Ok);
        let response = dialog.run();
        dialog.close();
        if response == ResponseType::Ok {
            if !confirm_only {
                op.set_username(Some(&user_entry.text()));
                op.set_password(Some(&pass_entry.text()));
                op.set_password_save(gio::PasswordSave::ForSession);
            }
            op.reply(gio::MountOperationResult::Handled);
        } else {
            op.reply(gio::MountOperationResult::Unhandled);
        }
    });
    op
}

/// Mount a remote location URI through GVFS (SFTP/FTP/SMB/WebDAV/NFS).
/// On success the mount appears in the sidebar via VolumeMonitor signals.
pub(super) fn mount_remote_uri(uri: &str, window: &ApplicationWindow) {
    let file = gio::File::for_uri(uri);
    let op = remote_mount_operation(window);
    let error_window = window.clone();
    file.mount_enclosing_volume(
        gio::MountMountFlags::NONE,
        Some(&op),
        gio::Cancellable::NONE,
        move |result| {
            if let Err(error) = result {
                crate::dialogs::show_error(
                    Some(&error_window),
                    &format!("Cannot connect to remote folder: {error}"),
                );
            }
        },
    );
}

/// "Connect to Remote Folder" dialog: protocol, server, port, folder,
/// username, password, and anonymous toggle.
pub(super) fn show_connect_remote(parent: &ApplicationWindow) {
    let dialog = gtk::Dialog::with_buttons(
        Some("Connect to Remote Folder"),
        Some(parent),
        DialogFlags::MODAL,
        &[
            ("Cancel", ResponseType::Cancel),
            ("Connect", ResponseType::Ok),
        ],
    );
    dialog.set_default_size(420, 200);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin(12);

    let protocols = [
        ("SSH / SFTP", "sftp", 22),
        ("FTP", "ftp", 21),
        ("Windows share (SMB)", "smb", 445),
        ("WebDAV", "dav", 80),
        ("WebDAV (secure)", "davs", 443),
        ("NFS", "nfs", 2049),
    ];
    let combo = gtk::ComboBoxText::new();
    for (label, _, _) in &protocols {
        combo.append_text(label);
    }
    combo.set_active(Some(0));

    let server = Entry::new();
    server.set_placeholder_text(Some("Server (host or IP)"));
    server.set_hexpand(true);
    let port = Entry::new();
    port.set_placeholder_text(Some("Port"));
    port.set_width_chars(6);
    let folder = Entry::new();
    folder.set_placeholder_text(Some("Folder (optional)"));
    folder.set_hexpand(true);
    let username = Entry::new();
    username.set_placeholder_text(Some("Username (optional)"));
    let password = Entry::new();
    password.set_placeholder_text(Some("Password (optional)"));
    password.set_visibility(false);
    password.set_activates_default(true);
    let anonymous = gtk::CheckButton::with_label("Connect anonymously");
    let this_combo_port = port.clone();
    let this_combo_index = combo.clone();
    combo.connect_changed(move |combo| {
        let index = combo.active().unwrap_or(0) as usize;
        if let Some((_, _, default_port)) = protocols.get(index) {
            this_combo_port.set_text(&default_port.to_string());
        }
        let _ = index;
        let _ = &this_combo_index;
    });
    port.set_text("22");

    content.add(&combo);
    for entry in [&server, &port, &folder, &username, &password] {
        content.add(entry);
    }
    content.add(&anonymous);

    dialog.show_all();
    dialog.set_default_response(ResponseType::Ok);
    let accepted = dialog.run() == ResponseType::Ok;
    let uri = if accepted {
        let index = combo.active().unwrap_or(0) as usize;
        let (_, scheme, _) = protocols[index];
        let host = server.text().trim().to_owned();
        let port_text = port.text().trim().to_owned();
        let folder_text = folder.text().trim().to_owned();
        let user = username.text().trim().to_owned();
        let pass = password.text().to_owned();
        let anonymous = anonymous.is_active();
        if host.is_empty() {
            None
        } else {
            let mut authority = String::new();
            if !anonymous && !user.is_empty() {
                authority.push_str(&format!("{}@", percent_encode_userinfo(&user)));
            }
            authority.push_str(&host);
            if !port_text.is_empty() {
                authority.push_str(&format!(":{port_text}"));
            }
            let mut uri = format!("{scheme}://{authority}");
            if !folder_text.is_empty() {
                let folder_text = folder_text.trim_start_matches('/');
                uri.push('/');
                uri.push_str(folder_text);
            }
            let _ = pass; // password is collected by the mount operation
            Some(uri)
        }
    } else {
        None
    };
    dialog.close();
    if let Some(uri) = uri {
        mount_remote_uri(&uri, parent);
    } else if accepted {
        crate::dialogs::show_error(Some(parent), "Please enter a server name.");
    }
}

/// Percent-encode userinfo (keep unreserved + sub-delims, encode the rest).
pub(super) fn percent_encode_userinfo(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if unreserved {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(super) fn open_with_menu_item(
    window: &ApplicationWindow,
    path: &Path,
    configured_terminal: &str,
) -> gtk::MenuItem {
    let item = gtk::MenuItem::with_label("Open With");
    let submenu = gtk::Menu::new();

    // Guess from the basename only: guessing from the full path can pick
    // odd specializations (notes.txt -> text/x-log), which no app lists.
    let (mime, _) = gio::content_type_guess(path.file_name().map(Path::new), &[]);
    let default = gio::AppInfo::default_for_type(&mime, true);
    let mut apps: Vec<gio::AppInfo> = gio::AppInfo::all()
        .into_iter()
        .filter(|app| {
            app.should_show()
                && app.supported_types().iter().any(|supported| {
                    // Exact, wildcard, or subclass (e.g. text/x-log is-a
                    // text/plain) matches all count.
                    supported.as_str() == mime.as_str()
                        || (supported.ends_with("/*")
                            && mime.starts_with(&format!("{}/", &supported[..supported.len() - 2])))
                        || gio::content_type_is_a(&mime, supported)
                })
        })
        .collect();
    apps.sort_by_key(|app| app.name().to_lowercase());
    if let Some(default) = &default {
        apps.retain(|app| app.id() != default.id());
        apps.insert(0, default.clone());
    }

    let file = gio::File::for_path(path);
    for app in apps.into_iter().take(12) {
        let name = app.name().to_string();
        let entry = menu_item(&name, "");
        let launch_file = file.clone();
        let error_window = window.clone();
        let configured = configured_terminal.to_owned();
        entry.connect_activate(move |_| {
            launch_app_on_file(&app, &launch_file, &error_window, &configured);
        });
        submenu.append(&entry);
    }

    submenu.append(&gtk::SeparatorMenuItem::new());
    let other = menu_item("Other Application…", "");
    let chooser_window = window.clone();
    let chooser_path = path.to_path_buf();
    let chooser_terminal = configured_terminal.to_owned();
    other.connect_activate(move |_| {
        let window = chooser_window.clone();
        let path = chooser_path.clone();
        let configured_terminal = chooser_terminal.clone();
        // Open after the menu has popped down so its grab cannot swallow
        // the modal chooser (same pattern as Preferences/About).
        glib::idle_add_local_once(move || {
            let file = gio::File::for_path(&path);
            let dialog = gtk::AppChooserDialog::new(Some(&window), DialogFlags::MODAL, &file);
            dialog.set_title("Open With");
            let response = dialog.run();
            if response == ResponseType::Ok {
                if let Some(app) = dialog.app_info() {
                    launch_app_on_file(&app, &file, &window, &configured_terminal);
                }
            }
            dialog.close();
        });
    });
    submenu.append(&other);

    item.set_submenu(Some(&submenu));
    item
}

pub(super) fn copy_path_submenu(page: BrowserPage, fixed: Option<PathBuf>) -> gtk::MenuItem {
    let item = gtk::MenuItem::with_label("Copy Path");
    let submenu = gtk::Menu::new();
    for (label, as_uri) in [("Path", false), ("Path as URI", true)] {
        let entry = gtk::MenuItem::with_label(label);
        let page = page.clone();
        let fixed = fixed.clone();
        entry.connect_activate(move |_| {
            let paths = match &fixed {
                Some(path) => vec![path.clone()],
                None => page.selected_paths(),
            };
            page.copy_paths_to_clipboard(&paths, as_uri);
        });
        submenu.append(&entry);
    }
    item.set_submenu(Some(&submenu));
    item
}

pub(super) fn terminal_command_candidate(
    command: &str,
    dir: &Path,
) -> Option<(OsString, Vec<OsString>)> {
    let mut parts = command.split_whitespace();
    let program = parts.next()?;
    let has_placeholder = command.contains("{dir}");
    let mut args: Vec<OsString> = parts
        .map(|arg| arg.replace("{dir}", &dir.to_string_lossy()).into())
        .collect();
    if !has_placeholder {
        let base = Path::new(program)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.to_owned());
        if matches!(base.as_str(), "st" | "st-rust") {
            // st-family terminals start the shell in $HOME regardless
            // of the inherited cwd, so enter via -e and cd first.
            args.extend([
                "-e".into(),
                "sh".into(),
                "-c".into(),
                "cd -- \"$1\"; \"${SHELL:-sh}\"; kill -TERM \"$PPID\" 2>/dev/null".into(),
                "sh".into(),
                dir.as_os_str().to_os_string(),
            ]);
            return Some((OsString::from(program), args));
        }
        append_terminal_cwd_args(&base, &mut args, dir);
    }
    Some((OsString::from(program), args))
}

/// Append the working-directory flag `base` understands (nothing for
/// terminals that simply inherit the child process's cwd).
pub(super) fn append_terminal_cwd_args(base: &str, args: &mut Vec<OsString>, dir: &Path) {
    match base {
        "gnome-terminal" | "mate-terminal" | "xfce4-terminal" | "lxterminal" | "tilix" | "foot" => {
            let mut arg = OsString::from("--working-directory=");
            arg.push(dir);
            args.push(arg);
        }
        "konsole" => {
            args.push("--workdir".into());
            args.push(dir.as_os_str().to_os_string());
        }
        "alacritty" => {
            args.push("--working-directory".into());
            args.push(dir.as_os_str().to_os_string());
        }
        "kitty" => {
            args.push("--directory".into());
            args.push(dir.as_os_str().to_os_string());
        }
        "wezterm" if args.is_empty() => {
            *args = vec![
                "start".into(),
                "--cwd".into(),
                dir.as_os_str().to_os_string(),
            ];
        }
        _ => {}
    }
}

pub(super) fn program_in_path(program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    use std::os::unix::fs::PermissionsExt;
    env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let candidate = dir.join(program);
                candidate
                    .metadata()
                    .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// Terminal (program, args-before-command, basename) for running a command
/// inside a terminal in `dir`: configured terminal first, then `$TERMINAL`,
/// then the first installed known terminal.
pub(super) fn terminal_prefix(
    dir: &Path,
    configured: &str,
) -> Option<(OsString, Vec<OsString>, String)> {
    let from_command = |command: &str| -> Option<(OsString, Vec<OsString>, String)> {
        let mut parts = command.split_whitespace();
        let program = parts.next()?;
        let has_placeholder = command.contains("{dir}");
        let mut args: Vec<OsString> = parts
            .map(|arg| arg.replace("{dir}", &dir.to_string_lossy()).into())
            .collect();
        let base = Path::new(program)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.to_owned());
        if matches!(base.as_str(), "st" | "st-rust") && !has_placeholder {
            // The editor argv appended by the caller becomes the -e
            // command's "$@" tail, run after cd-ing to `dir`.
            args.extend([
                "-e".into(),
                "sh".into(),
                "-c".into(),
                // Not exec: kill our parent st-rust once the editor
                // exits; it lingers after its command ends.
                "cd -- \"$1\"; shift; \"$@\"; kill -TERM \"$PPID\" 2>/dev/null".into(),
                "sh".into(),
                dir.as_os_str().to_os_string(),
            ]);
        } else if !has_placeholder {
            append_terminal_cwd_args(&base, &mut args, dir);
        }
        Some((OsString::from(program), args, base))
    };

    if let Some(prefix) = from_command(configured) {
        return Some(prefix);
    }
    if let Ok(env_terminal) = env::var("TERMINAL") {
        if let Some(prefix) = from_command(&env_terminal) {
            return Some(prefix);
        }
    }
    for name in [
        "x-terminal-emulator",
        "gnome-terminal",
        "konsole",
        "xfce4-terminal",
        "mate-terminal",
        "lxterminal",
        "tilix",
        "alacritty",
        "kitty",
        "foot",
        "wezterm",
        "st-rust",
        "st",
        "urxvt",
        "terminator",
        "xterm",
    ] {
        if program_in_path(name) {
            return from_command(name);
        }
    }
    None
}

/// Whether `app` needs a terminal to run (desktop entry `Terminal=true`,
/// or a known TUI program when the entry doesn't say).
pub(super) fn app_needs_terminal(app: &gio::AppInfo) -> bool {
    if let Some(desktop) = app.downcast_ref::<gio::DesktopAppInfo>() {
        if let Some(value) = desktop.string("Terminal") {
            return value == "true";
        }
    }
    let exe = app
        .commandline()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    matches!(
        exe.as_str(),
        "nvim" | "vim" | "vi" | "nano" | "hx" | "helix" | "kak" | "micro" | "joe" | "ed" | "emacs"
    )
}

/// Run `app` on `file` inside the default terminal. Needed because GLib
/// can only do this itself when a default `x-terminal-emulator` app is
/// registered; when none is (e.g. st-rust declares no such MIME type),
/// GLib fails with "Unable to find terminal required for application".
/// Tokenize a desktop-entry Exec string (whitespace split with double
/// quotes and backslash escapes, per the Desktop Entry Spec).
pub(super) fn split_exec(command: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut started = false;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if in_quotes => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    started = true;
                }
            }
            '"' => {
                in_quotes = !in_quotes;
                started = true;
            }
            ' ' | '\t' if !in_quotes => {
                if started || !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            _ => {
                current.push(c);
                started = true;
            }
        }
    }
    if started || !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Expand an Exec command line for one file: `%f`/`%F` become the path,
/// `%u`/`%U` the URI, `%%` a literal percent, other field codes are dropped.
pub(super) fn editor_argv(commandline: &str, path: &Path, uri: &str) -> Vec<OsString> {
    let mut argv = Vec::new();
    for token in split_exec(commandline) {
        if token == "%f" || token == "%F" {
            argv.push(path.as_os_str().to_os_string());
            continue;
        }
        if token == "%u" || token == "%U" {
            argv.push(uri.into());
            continue;
        }
        let mut expanded = String::new();
        let mut chars = token.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                expanded.push(c);
                continue;
            }
            match chars.next() {
                Some('%') => expanded.push('%'),
                Some('f') | Some('F') => expanded.push_str(&path.to_string_lossy()),
                Some('u') | Some('U') => expanded.push_str(uri),
                Some(_) => {}
                None => expanded.push('%'),
            }
        }
        if !expanded.is_empty() {
            argv.push(expanded.into());
        }
    }
    argv
}

/// Spawn `command` and reap it on a helper thread so exited terminals
/// don't linger as zombies (we otherwise drop the `Child` handle).
pub(super) fn spawn_reaping(command: &mut std::process::Command) -> std::io::Result<()> {
    let mut child = command.spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub(super) fn launch_in_default_terminal(
    app: &gio::AppInfo,
    file: &gio::File,
    configured_terminal: &str,
) -> bool {
    let Some(path) = file.path() else {
        return false;
    };
    let Some(dir) = path.parent().map(Path::to_path_buf) else {
        return false;
    };
    let Some(commandline) = app.commandline() else {
        return false;
    };
    // g_app_info_get_commandline returns the raw Exec string (field codes
    // included, e.g. "nvim %F"), so tokenize and expand it ourselves.
    let uri = bookmarks::path_to_uri(&path);
    let editor_argv = editor_argv(&commandline.to_string_lossy(), &path, &uri);
    if editor_argv.is_empty() {
        return false;
    }
    let Some((program, mut args, base)) = terminal_prefix(&dir, configured_terminal) else {
        return false;
    };
    match base.as_str() {
        "st" | "st-rust" | "kitty" | "foot" | "wezterm" => {
            // Prefix already ends where the command goes, or the terminal
            // runs trailing args as the command directly.
        }
        "gnome-terminal" | "mate-terminal" => args.push("--".into()),
        "terminator" => args.push("-x".into()),
        _ => args.push("-e".into()),
    }
    args.extend(editor_argv);
    let mut command = std::process::Command::new(&program);
    command.args(&args).current_dir(&dir);
    spawn_reaping(&mut command).is_ok()
}

/// Launch `app` on `file`, wrapping terminal applications in the default
/// terminal so TUI editors (nvim, vim, ...) get a TTY.
pub(super) fn launch_app_on_file(
    app: &gio::AppInfo,
    file: &gio::File,
    window: &ApplicationWindow,
    configured_terminal: &str,
) {
    if app_needs_terminal(app) && launch_in_default_terminal(app, file, configured_terminal) {
        return;
    }
    let context = gio::AppLaunchContext::new();
    if let Err(error) = app.launch(std::slice::from_ref(file), Some(&context)) {
        crate::dialogs::show_error(
            Some(window),
            &format!("Cannot open with {}: {error}", app.name()),
        );
    }
}

pub(super) fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub(super) fn window_default_path(config: &AppConfig) -> PathBuf {
    config
        .get("last_folder")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .unwrap_or_else(home_dir)
}

pub(super) fn resolve_path(path: &Path) -> PathBuf {
    let path = expand_tilde(path);
    if path.is_absolute() {
        path
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    }
}

pub(super) fn resolve_path_for(current: &Path, path: &Path) -> PathBuf {
    let path = expand_tilde(path);
    if path.is_absolute() {
        path
    } else if path == Path::new("~") {
        home_dir()
    } else {
        current.join(path)
    }
}

pub(super) fn expand_tilde(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text == "~" {
        home_dir()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        path.to_path_buf()
    }
}

pub(super) fn parse_wallpaper_mode(mode: &str) -> crate::config::WallpaperMode {
    match mode {
        "color" => crate::config::WallpaperMode::Color,
        "stretch" => crate::config::WallpaperMode::Stretch,
        "fit" => crate::config::WallpaperMode::Fit,
        "center" => crate::config::WallpaperMode::Center,
        "tile" => crate::config::WallpaperMode::Tile,
        "crop" => crate::config::WallpaperMode::Crop,
        "screen" => crate::config::WallpaperMode::Screen,
        _ => crate::config::WallpaperMode::Fill,
    }
}

pub(super) fn set_clipboard_text(text: &str) {
    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    clipboard.set_text(text);
}

pub(super) fn set_clipboard_paths(window: &ApplicationWindow, paths: &[PathBuf]) {
    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    let text = paths
        .iter()
        .map(|path| bookmarks::path_to_uri(path))
        .collect::<Vec<_>>()
        .join("\n");
    clipboard.set_text(&text);
    let _ = window;
}

pub(super) fn launch_path(parent: Option<&ApplicationWindow>, path: &Path) {
    let uri = bookmarks::path_to_uri(path);
    if let Err(error) = gtk::show_uri_on_window(parent, &uri, gtk::current_event_time()) {
        crate::dialogs::show_error(parent, &format!("Cannot open {}: {error}", path.display()));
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
        let dir = std::env::temp_dir().join(format!(
            "pcmanfm-rs-rename-dir-{}-{stamp}",
            std::process::id()
        ));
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
}
