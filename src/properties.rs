//! Properties dialog and executable-bit helpers.

use std::{cell::Cell, fs, os::unix::fs::MetadataExt, path::Path, rc::Rc};

use gtk::{
    gio, prelude::*, Align, ApplicationWindow, DialogFlags, Label, Orientation, ResponseType,
};

use crate::{
    dialogs::show_error,
    format::{folder_size, format_size_detailed, format_time, mount_filesystem_info, FolderSize},
};

use std::thread;

const ICON_PX: i32 = 72;

/// A rounded panel holding related rows.
fn card(content: &gtk::Box) -> gtk::Box {
    let card = gtk::Box::new(Orientation::Vertical, 8);
    card.style_context().add_class("folnix-card");
    content.pack_start(&card, false, false, 0);
    card
}

fn grid(card: &gtk::Box) -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.set_row_spacing(8);
    grid.set_column_spacing(16);
    card.add(&grid);
    grid
}

/// Add a "key  value" row and return the value label.
fn row(grid: &gtk::Grid, key: &str, value: &str) -> Label {
    let top = grid.children().len() as i32 / 2;
    let key = Label::new(Some(key));
    key.set_halign(Align::End);
    key.set_valign(Align::Start);
    key.style_context().add_class("dim-label");
    let value = Label::new(Some(value));
    value.set_halign(Align::Start);
    value.set_xalign(0.0);
    value.set_hexpand(true);
    value.set_line_wrap(true);
    value.set_line_wrap_mode(gtk::pango::WrapMode::WordChar);
    value.set_max_width_chars(36);
    value.set_selectable(true);
    grid.attach(&key, 0, top, 1, 1);
    grid.attach(&value, 1, top, 1, 1);
    value
}

/// Large picture for the header: the image itself, else its type's icon.
fn header_image(path: &Path, is_dir: bool) -> gtk::Image {
    if !is_dir && crate::thumbs::is_image(path) {
        // Only regular files: opening a FIFO would hang the dialog.
        if path.is_file() {
            if let Ok(pixbuf) =
                gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, ICON_PX, ICON_PX, true)
            {
                return gtk::Image::from_pixbuf(Some(&pixbuf));
            }
        }
    }
    let image = gtk::Image::from_gicon(
        &gio::content_type_get_icon(&content_type(path, is_dir)),
        gtk::IconSize::Dialog,
    );
    image.set_pixel_size(ICON_PX);
    image
}

fn content_type(path: &Path, is_dir: bool) -> gtk::glib::GString {
    if is_dir {
        return "inode/directory".into();
    }
    gio::content_type_guess(Some(path), &[]).0
}

/// `rwxr-xr-x (755)`
fn permissions_text(mode: u32) -> String {
    let mut text: String = (0..9)
        .map(|bit| {
            if mode & (0o400 >> bit) != 0 {
                ['r', 'w', 'x'][bit % 3]
            } else {
                '-'
            }
        })
        .collect();
    text.push_str(&format!("  ({:o})", mode & 0o7777));
    text
}

fn time_text(time: std::io::Result<std::time::SystemTime>) -> String {
    time.map(format_time).unwrap_or_else(|_| "—".into())
}

/// The name an id has in `/etc/passwd` or `/etc/group`, else the number.
fn account_name(database: &str, id: u32) -> String {
    fs::read_to_string(database)
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                let mut fields = line.split(':');
                let name = fields.next()?;
                let number: u32 = fields.nth(1)?.parse().ok()?;
                (number == id).then(|| name.to_owned())
            })
        })
        .unwrap_or_else(|| id.to_string())
}

pub fn show_properties(parent: &ApplicationWindow, path: &Path) {
    let metadata = fs::symlink_metadata(path);

    let dialog = gtk::Dialog::with_buttons(
        Some("Properties"),
        Some(parent),
        DialogFlags::MODAL,
        &[("Close", ResponseType::Close)],
    );
    dialog.set_default_size(460, -1);
    let content = dialog.content_area();
    content.set_spacing(12);
    content.set_margin(16);

    match &metadata {
        Err(error) => {
            let label = Label::new(Some(&format!("Cannot read properties: {error}")));
            label.set_line_wrap(true);
            content.add(&label);
        }
        Ok(metadata) => {
            let is_dir = metadata.is_dir();
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            let kind = if metadata.file_type().is_symlink() {
                "Symbolic link".to_owned()
            } else if is_dir {
                "Folder".to_owned()
            } else {
                gio::content_type_get_description(&content_type(path, false)).to_string()
            };

            let header = gtk::Box::new(Orientation::Horizontal, 16);
            header.style_context().add_class("folnix-card");
            header.pack_start(&header_image(path, is_dir), false, false, 0);
            let titles = gtk::Box::new(Orientation::Vertical, 4);
            titles.set_valign(Align::Center);
            let title = Label::new(Some(&name));
            title.style_context().add_class("folnix-title");
            title.set_halign(Align::Start);
            title.set_xalign(0.0);
            title.set_line_wrap(true);
            title.set_line_wrap_mode(gtk::pango::WrapMode::WordChar);
            title.set_max_width_chars(28);
            title.set_selectable(true);
            let subtitle = Label::new(Some(&kind));
            subtitle.set_halign(Align::Start);
            subtitle.style_context().add_class("dim-label");
            titles.add(&title);
            titles.add(&subtitle);
            header.pack_start(&titles, true, true, 0);
            content.pack_start(&header, false, false, 0);

            let general_card = card(&content);
            let general = grid(&general_card);
            row(
                &general,
                "Location",
                &path
                    .parent()
                    .map(|parent| parent.display().to_string())
                    .unwrap_or_default(),
            );
            if metadata.file_type().is_symlink() {
                if let Ok(target) = fs::read_link(path) {
                    row(&general, "Points to", &target.display().to_string());
                }
            }
            if is_dir {
                if let Some((free, total)) = mount_filesystem_info(path) {
                    // A mount root (drive/phone): report the filesystem
                    // instead of walking the whole volume.
                    row(&general, "Capacity", &format_size_detailed(total));
                    row(&general, "Free", &format_size_detailed(free));
                    let bar = gtk::ProgressBar::new();
                    if total > 0 {
                        bar.set_fraction(total.saturating_sub(free) as f64 / total as f64);
                    }
                    general_card.add(&bar);
                } else {
                    // Folder totals can be slow on big trees, so walk on a
                    // worker thread and fill the rows in when it finishes.
                    let size_label = row(&general, "Size", "Calculating…");
                    let items_label = row(&general, "Contains", "Calculating…");
                    let (sender, receiver) = async_channel::unbounded();
                    crate::ui::spawn_forwarder(receiver, move |total: FolderSize| {
                        size_label.set_text(&format_size_detailed(total.bytes));
                        items_label.set_text(&format!("{} items", total.items));
                        false
                    });
                    let target = path.to_path_buf();
                    thread::spawn(move || {
                        let _ = sender.send_blocking(folder_size(&target));
                    });
                }
            } else {
                row(&general, "Size", &format_size_detailed(metadata.len()));
            }

            let times = grid(&card(&content));
            row(&times, "Modified", &time_text(metadata.modified()));
            row(&times, "Accessed", &time_text(metadata.accessed()));

            let access_card = card(&content);
            let access = grid(&access_card);
            row(
                &access,
                "Owner",
                &account_name("/etc/passwd", metadata.uid()),
            );
            row(
                &access,
                "Group",
                &account_name("/etc/group", metadata.gid()),
            );
            let mode_label = row(&access, "Permissions", &permissions_text(metadata.mode()));

            // Scripts and AppImages usually need the executable bit before
            // the desktop can launch them. Offer the toggle only there.
            if is_executable_candidate(path, metadata) {
                let line = gtk::Box::new(Orientation::Horizontal, 12);
                let text = Label::new(Some("Allow executing file as program"));
                text.set_halign(Align::Start);
                let toggle = gtk::Switch::new();
                toggle.set_valign(Align::Center);
                toggle.set_active(is_executable(metadata));
                line.pack_start(&text, true, true, 0);
                line.pack_end(&toggle, false, false, 0);
                access_card.add(&line);

                let target = path.to_path_buf();
                let error_parent = parent.clone();
                // Reverting a failed toggle flips the switch again; guard
                // against re-entering the handler while we do that.
                let updating = Rc::new(Cell::new(false));
                toggle.connect_active_notify(move |toggle| {
                    if updating.get() {
                        return;
                    }
                    if let Err(error) = set_executable(&target, toggle.is_active()) {
                        updating.set(true);
                        toggle.set_active(!toggle.is_active());
                        updating.set(false);
                        show_error(
                            Some(&error_parent),
                            &format!(
                                "Cannot change the executable permission for {}: {error}",
                                target.display()
                            ),
                        );
                    } else if let Ok(metadata) = fs::metadata(&target) {
                        mode_label.set_text(&permissions_text(metadata.mode()));
                    }
                });
            }
        }
    }

    dialog.show_all();
    // Keep the title from starting out selected.
    if let Some(button) = dialog.widget_for_response(ResponseType::Close) {
        button.grab_focus();
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_read_like_ls() {
        assert_eq!(permissions_text(0o100_755), "rwxr-xr-x  (755)");
        assert_eq!(permissions_text(0o100_640), "rw-r-----  (640)");
    }
}
