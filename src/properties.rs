//! Properties dialog and executable-bit helpers.

use std::{cell::Cell, fs, path::Path, rc::Rc};

use gtk::{glib, prelude::*, Align, ApplicationWindow, DialogFlags, Label, ResponseType};

use crate::{
    dialogs::show_error,
    format::{folder_size, format_size_detailed, format_time, mount_filesystem_info, FolderSize},
};

use std::thread;

fn add_property_row(content: &gtk::Box, text: &str) -> Label {
    let label = Label::new(Some(text));
    label.set_halign(Align::Start);
    label.set_selectable(true);
    content.add(&label);
    label
}

pub fn show_properties(parent: &ApplicationWindow, path: &Path) {
    let metadata = fs::symlink_metadata(path);

    let dialog = gtk::Dialog::with_buttons(
        Some("Properties"),
        Some(parent),
        DialogFlags::MODAL,
        &[("Close", ResponseType::Close)],
    );
    dialog.set_default_size(420, 160);
    let content = dialog.content_area();
    content.set_spacing(10);
    content.set_margin(12);

    match &metadata {
        Err(error) => {
            add_property_row(&content, &format!("Cannot read properties: {error}"));
        }
        Ok(metadata) => {
            let kind = if metadata.is_dir() {
                "Folder"
            } else if metadata.file_type().is_symlink() {
                "Symbolic link"
            } else {
                "File"
            };
            let modified = metadata
                .modified()
                .map(format_time)
                .unwrap_or_else(|_| "—".into());
            let readonly = if metadata.permissions().readonly() {
                "yes"
            } else {
                "no"
            };
            add_property_row(
                &content,
                &format!(
                    "Name: {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ),
            );
            add_property_row(
                &content,
                &format!(
                    "Location: {}",
                    path.parent()
                        .map(|parent| parent.display().to_string())
                        .unwrap_or_default()
                ),
            );
            add_property_row(&content, &format!("Type: {kind}"));

            if metadata.is_dir() {
                if let Some((free, total)) = mount_filesystem_info(path) {
                    // A mount root (drive/phone): report the filesystem
                    // instead of walking the whole volume.
                    add_property_row(&content, &format!("Size: {}", format_size_detailed(total)));
                    add_property_row(&content, &format!("Free: {}", format_size_detailed(free)));
                } else {
                    // Folder totals can be slow on big trees, so walk on a worker
                    // thread and fill the rows in when the result arrives.
                    let size_label = add_property_row(&content, "Size: Calculating…");
                    let items_label = add_property_row(&content, "Items: Calculating…");
                    #[allow(deprecated)]
                    let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
                    receiver.attach(None, move |total: FolderSize| {
                        size_label
                            .set_text(&format!("Size: {}", format_size_detailed(total.bytes)));
                        items_label.set_text(&format!("Items: {}", total.items));
                        glib::ControlFlow::Break
                    });
                    let target = path.to_path_buf();
                    thread::spawn(move || {
                        let _ = sender.send(folder_size(&target));
                    });
                }
            } else {
                add_property_row(
                    &content,
                    &format!("Size: {}", format_size_detailed(metadata.len())),
                );
            }
            add_property_row(&content, &format!("Modified: {modified}"));
            add_property_row(&content, &format!("Read-only: {readonly}"));
        }
    }

    if let Ok(metadata) = &metadata {
        // Scripts and AppImages usually need the executable bit before the
        // desktop can launch them. Offer the toggle only where it matters.
        if is_executable_candidate(path, metadata) {
            let checkbox = gtk::CheckButton::with_label("Allow executing file as program");
            checkbox.set_active(is_executable(metadata));
            let target = path.to_path_buf();
            let error_parent = parent.clone();
            // Reverting a failed toggle flips the button again; guard against
            // re-entering the handler while we do that.
            let updating = Rc::new(Cell::new(false));
            checkbox.connect_toggled(move |button| {
                if updating.get() {
                    return;
                }
                if let Err(error) = set_executable(&target, button.is_active()) {
                    updating.set(true);
                    button.set_active(!button.is_active());
                    updating.set(false);
                    show_error(
                        Some(&error_parent),
                        &format!(
                            "Cannot change the executable permission for {}: {error}",
                            target.display()
                        ),
                    );
                }
            });
            content.add(&checkbox);

            let hint = Label::new(Some(
                "Sets the executable bit for scripts and AppImages. The change is applied immediately.",
            ));
            hint.set_halign(Align::Start);
            hint.set_line_wrap(true);
            hint.style_context().add_class("dim-label");
            content.add(&hint);
        }
    }

    dialog.show_all();
    dialog.run();
    dialog.close();
}

pub fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

pub fn set_executable(path: &Path, executable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)?.permissions().mode();
    let mode = if executable {
        mode | 0o111
    } else {
        mode & !0o111
    };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// Whether the Properties dialog should offer the executable-bit toggle.
/// Shell scripts and AppImages are the common case, including files whose
/// extension does not advertise their type.
pub fn is_executable_candidate(path: &Path, metadata: &fs::Metadata) -> bool {
    if !metadata.is_file() {
        return false;
    }

    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    const SCRIPT_EXTENSIONS: &[&str] = &[
        ".sh", ".bash", ".zsh", ".fish", ".ksh", ".csh", ".run", ".bin",
    ];
    if name.ends_with(".appimage")
        || SCRIPT_EXTENSIONS
            .iter()
            .any(|extension| name.ends_with(extension))
    {
        return true;
    }

    // Shebang scripts and ELF binaries (AppImages are ELF files even when the
    // name has no extension) still deserve the toggle.
    use std::io::Read;
    let mut header = [0u8; 4];
    let read = fs::File::open(path)
        .and_then(|mut file| file.read(&mut header))
        .unwrap_or(0);
    (read >= 2 && &header[..2] == b"#!") || (read >= 4 && &header[..4] == b"\x7fELF")
}
