//! Properties dialog and executable-bit helpers.

use crate::checksum::{digest_file, Digests};
use crate::i18n::{translate as tr, translate_args as trf};
use std::{
    cell::{Cell, RefCell},
    fs, io,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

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

/// Set or clear permission bits, never through a symbolic link.
fn change_mode(path: &Path, bit: u32, on: bool) -> io::Result<u32> {
    // O_PATH works even on a file we cannot read.
    let handle = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = handle.metadata()?;
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the item is now a link",
        ));
    }
    let old = metadata.mode() & 0o7777;
    let mode = if on { old | bit } else { old & !bit };
    fs::set_permissions(
        format!("/proc/self/fd/{}", handle.as_raw_fd()),
        fs::Permissions::from_mode(mode),
    )?;
    Ok(mode)
}

/// Nine check boxes for read, write and execute. Returns them with their
/// bits, so other controls can keep them up to date.
fn permission_boxes(card: &gtk::Box, mode: u32, is_dir: bool) -> Vec<(gtk::CheckButton, u32)> {
    let grid = gtk::Grid::new();
    grid.set_row_spacing(4);
    grid.set_column_spacing(18);
    let execute = if is_dir { tr("Open") } else { tr("Execute") };
    for (column, title) in [tr("Read"), tr("Write"), execute].into_iter().enumerate() {
        let label = Label::new(Some(title));
        label.style_context().add_class("dim-label");
        grid.attach(&label, column as i32 + 1, 0, 1, 1);
    }
    let mut boxes = Vec::new();
    for (row, who) in [tr("Owner"), tr("Group"), tr("Others")]
        .into_iter()
        .enumerate()
    {
        let label = Label::new(Some(who));
        label.set_halign(Align::Start);
        grid.attach(&label, 0, row as i32 + 1, 1, 1);
        for column in 0..3 {
            let bit = 0o400 >> (row * 3 + column);
            let check = gtk::CheckButton::new();
            check.set_halign(Align::Center);
            check.set_active(mode & bit != 0);
            let name = format!("{who}: {}", [tr("Read"), tr("Write"), execute][column]);
            check.set_tooltip_text(Some(&name));
            grid.attach(&check, column as i32 + 1, row as i32 + 1, 1, 1);
            boxes.push((check, bit));
        }
    }
    card.add(&grid);
    boxes
}

/// Calculate checksums on request, and compare them with one the user
/// pastes. Setting `cancel` stops the calculation.
fn checksum_card(content: &gtk::Box, path: &Path, cancel: &Arc<AtomicBool>) {
    let card = card(content);
    let button = gtk::Button::with_label(tr("Calculate checksum"));
    button.set_halign(Align::Start);
    card.add(&button);

    let result = Label::new(None);
    result.set_selectable(true);
    result.set_xalign(0.0);
    result.set_line_wrap(true);
    result.set_line_wrap_mode(gtk::pango::WrapMode::Char);
    result.set_max_width_chars(36);
    result.set_no_show_all(true);
    card.add(&result);

    let expected = gtk::Entry::new();
    expected.set_placeholder_text(Some(tr("Paste the published SHA-256 or SHA-512")));
    card.add(&expected);
    let verdict = Label::new(None);
    verdict.set_halign(Align::Start);
    verdict.set_no_show_all(true);
    card.add(&verdict);

    let digests = Rc::new(RefCell::new(None::<Digests>));
    let compare: Rc<dyn Fn()> = {
        let (digests, expected, verdict) = (digests.clone(), expected.clone(), verdict.clone());
        Rc::new(move || {
            let text = expected.text();
            match digests.borrow().as_ref() {
                Some(digests) if !text.trim().is_empty() => {
                    verdict.set_text(if digests.matches(&text) {
                        tr("✓ Matches: the file is intact")
                    } else {
                        tr("✗ Does not match")
                    });
                    verdict.show();
                }
                _ => verdict.hide(),
            }
        })
    };
    let changed = compare.clone();
    expected.connect_changed(move |_| changed());

    let path = path.to_path_buf();
    let cancel = cancel.clone();
    button.connect_clicked(move |button| {
        button.set_sensitive(false);
        button.set_label(tr("Calculating…"));
        let (sender, receiver) = async_channel::unbounded();
        let (button, result) = (button.clone(), result.clone());
        let (digests, compare) = (digests.clone(), compare.clone());
        crate::ui::spawn_forwarder(receiver, move |done: io::Result<Digests>| {
            match done {
                Ok(done) => {
                    result.set_text(&format!("SHA-256\n{}", done.sha256));
                    *digests.borrow_mut() = Some(done);
                    button.hide();
                    compare();
                }
                Err(error) => {
                    result.set_text(&trf("Cannot read the file: {}", &[&error]));
                    button.set_label(tr("Try again"));
                    button.set_sensitive(true);
                }
            }
            result.show();
            false
        });
        let (path, cancel) = (path.clone(), cancel.clone());
        thread::spawn(move || {
            let _ = sender.send_blocking(digest_file(&path, &cancel));
        });
    });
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
        Some(tr("Properties")),
        Some(parent),
        DialogFlags::MODAL,
        &[(tr("Close"), ResponseType::Close)],
    );
    dialog.set_default_size(460, -1);
    // Scrolls on small screens.
    let scroller = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_propagate_natural_height(true);
    scroller.set_max_content_height(540);
    let content = gtk::Box::new(Orientation::Vertical, 12);
    content.set_margin(16);
    scroller.add(&content);
    dialog.content_area().add(&scroller);
    // Stops a running checksum when the dialog closes.
    let cancel = Arc::new(AtomicBool::new(false));

    match &metadata {
        Err(error) => {
            let label = Label::new(Some(&trf("Cannot read properties: {}", &[&error])));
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
                tr("Symbolic link").to_owned()
            } else if is_dir {
                tr("Folder").to_owned()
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
                tr("Location"),
                &path
                    .parent()
                    .map(|parent| parent.display().to_string())
                    .unwrap_or_default(),
            );
            if metadata.file_type().is_symlink() {
                if let Ok(target) = fs::read_link(path) {
                    row(&general, tr("Points to"), &target.display().to_string());
                }
            }
            if is_dir {
                if let Some((free, total)) = mount_filesystem_info(path) {
                    // A mount root (drive/phone): report the filesystem
                    // instead of walking the whole volume.
                    row(&general, tr("Capacity"), &format_size_detailed(total));
                    row(&general, tr("Free"), &format_size_detailed(free));
                    let bar = gtk::ProgressBar::new();
                    if total > 0 {
                        bar.set_fraction(total.saturating_sub(free) as f64 / total as f64);
                    }
                    general_card.add(&bar);
                } else {
                    // Folder totals can be slow on big trees, so walk on a
                    // worker thread and fill the rows in when it finishes.
                    let size_label = row(&general, tr("Size"), tr("Calculating…"));
                    let items_label = row(&general, tr("Contains"), tr("Calculating…"));
                    let (sender, receiver) = async_channel::unbounded();
                    crate::ui::spawn_forwarder(receiver, move |total: FolderSize| {
                        size_label.set_text(&format_size_detailed(total.bytes));
                        items_label.set_text(&trf("{} items", &[&total.items]));
                        false
                    });
                    let target = path.to_path_buf();
                    thread::spawn(move || {
                        let _ = sender.send_blocking(folder_size(&target));
                    });
                }
            } else {
                row(&general, tr("Size"), &format_size_detailed(metadata.len()));
            }

            let times = grid(&card(&content));
            row(&times, tr("Modified"), &time_text(metadata.modified()));
            row(&times, tr("Accessed"), &time_text(metadata.accessed()));

            let access_card = card(&content);
            let access = grid(&access_card);
            row(
                &access,
                tr("Owner"),
                &account_name("/etc/passwd", metadata.uid()),
            );
            row(
                &access,
                tr("Group"),
                &account_name("/etc/group", metadata.gid()),
            );
            let mode_label = row(
                &access,
                tr("Permissions"),
                &permissions_text(metadata.mode()),
            );

            // Links have no permissions of their own, and only the owner
            // may change them.
            let editable = !metadata.file_type().is_symlink()
                && crate::ops::current_uid().is_some_and(|uid| uid == 0 || uid == metadata.uid());
            let boxes = Rc::new(permission_boxes(&access_card, metadata.mode(), is_dir));
            for (check, _) in boxes.iter() {
                check.set_sensitive(editable);
            }

            // Scripts and AppImages usually need the executable bit before
            // the desktop can launch them. Offer the toggle only there.
            let toggle = (editable && is_executable_candidate(path, metadata)).then(|| {
                let line = gtk::Box::new(Orientation::Horizontal, 12);
                let text = Label::new(Some(tr("Allow executing file as program")));
                text.set_halign(Align::Start);
                let toggle = gtk::Switch::new();
                toggle.set_valign(Align::Center);
                toggle.set_active(is_executable(metadata));
                line.pack_start(&text, true, true, 0);
                line.pack_end(&toggle, false, false, 0);
                access_card.add(&line);
                toggle
            });

            // Show what the disk says after any change, including a
            // failed one. The flag stops that from counting as input.
            let updating = Rc::new(Cell::new(false));
            let refresh: Rc<dyn Fn()> = {
                let target = path.to_path_buf();
                let (boxes, toggle) = (boxes.clone(), toggle.clone());
                let (updating, mode_label) = (updating.clone(), mode_label.clone());
                Rc::new(move || {
                    let Ok(metadata) = fs::symlink_metadata(&target) else {
                        return;
                    };
                    updating.set(true);
                    for (check, bit) in boxes.iter() {
                        check.set_active(metadata.mode() & bit != 0);
                    }
                    if let Some(toggle) = &toggle {
                        toggle.set_active(is_executable(&metadata));
                    }
                    mode_label.set_text(&permissions_text(metadata.mode()));
                    updating.set(false);
                })
            };
            let report = {
                let (target, parent) = (path.to_path_buf(), parent.clone());
                Rc::new(move |error: io::Error| {
                    show_error(
                        Some(&parent),
                        &trf(
                            "Cannot change the permissions of {}: {}",
                            &[&target.display(), &error],
                        ),
                    );
                })
            };
            for (check, bit) in boxes.iter() {
                let (bit, target) = (*bit, path.to_path_buf());
                let (updating, refresh) = (updating.clone(), refresh.clone());
                let report = report.clone();
                check.connect_toggled(move |check| {
                    if updating.get() {
                        return;
                    }
                    if let Err(error) = change_mode(&target, bit, check.is_active()) {
                        report(error);
                    }
                    refresh();
                });
            }
            if let Some(toggle) = &toggle {
                let target = path.to_path_buf();
                let (updating, refresh) = (updating.clone(), refresh.clone());
                toggle.connect_active_notify(move |toggle| {
                    if updating.get() {
                        return;
                    }
                    if let Err(error) = set_executable(&target, toggle.is_active()) {
                        report(error);
                    }
                    refresh();
                });
            }

            if metadata.is_file() {
                checksum_card(&content, path, &cancel);
            }
        }
    }

    dialog.show_all();
    // Keep the title from starting out selected.
    if let Some(button) = dialog.widget_for_response(ResponseType::Close) {
        button.grab_focus();
    }
    dialog.run();
    cancel.store(true, Ordering::Relaxed);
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
    fn mode_changes_touch_one_bit_and_skip_links() {
        let dir = std::env::temp_dir().join(format!("folnix-mode-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file");
        fs::write(&file, b"x").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o4600)).unwrap();
        assert_eq!(change_mode(&file, 0o040, true).unwrap(), 0o4640);
        // Works even after read permission is gone.
        assert_eq!(change_mode(&file, 0o400, false).unwrap(), 0o4240);
        assert_eq!(change_mode(&file, 0o400, true).unwrap(), 0o4640);
        let link = dir.join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(change_mode(&link, 0o001, true).is_err());
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o7777, 0o4640);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn permissions_read_like_ls() {
        assert_eq!(permissions_text(0o100_755), "rwxr-xr-x  (755)");
        assert_eq!(permissions_text(0o100_640), "rw-r-----  (640)");
    }
}
