//! Icon loading and type descriptions.

use super::*;

thread_local! {
    /// Foreground colour the sidebar's symbolic icons were last rendered
    /// with, so a theme or dark-mode switch can be detected and the
    /// places list rebuilt in the new colour.
    static SIDEBAR_FG: RefCell<Option<gdk::RGBA>> = const { RefCell::new(None) };
}

/// Current foreground colour of `widget`, opaque.
pub(super) fn widget_foreground(widget: &TreeView) -> gdk::RGBA {
    let color = widget.style_context().color(gtk::StateFlags::NORMAL);
    gdk::RGBA::new(color.red(), color.green(), color.blue(), 1.0)
}

/// True when `color` is the colour the sidebar icons already use.
pub(super) fn sidebar_icon_color_is_current(color: &gdk::RGBA) -> bool {
    SIDEBAR_FG.with(|slot| slot.borrow().as_ref() == Some(color))
}

pub(super) fn set_sidebar_icon_color(color: gdk::RGBA) {
    SIDEBAR_FG.with(|slot| *slot.borrow_mut() = Some(color));
}

/// Monochrome outline icon recoloured to the sidebar foreground, in the
/// flat style of modern sidebars. Themes without a `-symbolic` variant
/// make GTK fall back to the regular icon, which is returned unchanged.
pub(super) fn load_sidebar_icon(
    theme: &gtk::IconTheme,
    name: &str,
    size: i32,
) -> Option<gdk_pixbuf::Pixbuf> {
    let color = SIDEBAR_FG.with(|slot| slot.borrow().as_ref().cloned())?;
    let info = theme.lookup_icon(
        name,
        size,
        gtk::IconLookupFlags::FORCE_SIZE | gtk::IconLookupFlags::FORCE_SYMBOLIC,
    )?;
    info.load_symbolic(&color, None, None, None)
        .ok()
        .map(|(pixbuf, _was_symbolic)| pixbuf)
}

pub(super) fn load_theme_icon(
    theme: &gtk::IconTheme,
    name: &str,
    size: i32,
) -> Option<gdk_pixbuf::Pixbuf> {
    theme
        .load_icon(name, size, gtk::IconLookupFlags::FORCE_SIZE)
        .ok()
        .flatten()
}

/// Thumbnail fallback for formats gdk-pixbuf cannot decode here (HEIF/AVIF
/// without the heif loader, TIFF without the tiff loader, ...): convert with
/// the first available external tool (`heif-convert`, ImageMagick, then
/// ffmpeg) into a temp PNG and load that. Results land in the caller's
/// in-memory thumbnail cache, so conversion happens once per file.
pub(super) fn load_icon(
    state: &AppState,
    entry: &FileEntry,
    thumbnail: bool,
    icon_px: i32,
    thumbnail_px: i32,
) -> gdk_pixbuf::Pixbuf {
    if let Some(pixbuf) = application_icon(&state.icon_theme, &entry.path, icon_px) {
        return pixbuf;
    }
    if thumbnail && !entry.is_directory && crate::thumbs::is_image(&entry.path) {
        let cached = state
            .thumbnail_cache
            .borrow()
            .get(&entry.path)
            .filter(|(modified, size, _)| *modified == entry.modified && *size == thumbnail_px)
            .map(|(_, _, pixbuf)| pixbuf.clone());
        if let Some(pixbuf) = cached {
            return pixbuf;
        }
        let loaded =
            gdk_pixbuf::Pixbuf::from_file_at_scale(&entry.path, thumbnail_px, thumbnail_px, true)
                .ok()
                .or_else(|| crate::thumbs::convert_thumbnail(&entry.path, thumbnail_px));
        if let Some(pixbuf) = loaded {
            let mut cache = state.thumbnail_cache.borrow_mut();
            if cache.len() >= 512 {
                cache.clear();
            }
            cache.insert(
                entry.path.clone(),
                (entry.modified, thumbnail_px, pixbuf.clone()),
            );
            return pixbuf;
        }
    }
    let name = icon_name_for(entry);
    let theme = &state.icon_theme;
    load_theme_icon(theme, name, icon_px)
        .or_else(|| load_theme_icon(theme, "text-x-generic", icon_px))
        .or_else(|| load_theme_icon(theme, "folder", icon_px))
        .unwrap_or_else(|| blank_pixbuf(icon_px))
}

/// Small icon for the detailed list view, so rows are not 64px tall.
pub(super) fn load_list_icon(state: &AppState, entry: &FileEntry, size: i32) -> gdk_pixbuf::Pixbuf {
    let name = icon_name_for(entry);
    let theme = &state.icon_theme;
    if let Some(pixbuf) = application_icon(theme, &entry.path, size) {
        return pixbuf;
    }
    load_theme_icon(theme, name, size)
        .or_else(|| load_theme_icon(theme, "text-x-generic", size))
        .or_else(|| load_theme_icon(theme, "folder", size))
        .unwrap_or_else(|| blank_pixbuf(size))
}

/// The icon declared by an installed application's `.desktop` file.
fn application_icon(theme: &gtk::IconTheme, path: &Path, size: i32) -> Option<gdk_pixbuf::Pixbuf> {
    use gtk::gio::prelude::AppInfoExt;
    let installed = path.extension().is_some_and(|ext| ext == "desktop")
        && crate::apps::application_dirs()
            .iter()
            .any(|dir| path.starts_with(dir));
    if !installed {
        return None;
    }
    let icon = gtk::gio::DesktopAppInfo::from_filename(path)?.icon()?;
    theme
        .lookup_by_gicon(&icon, size, gtk::IconLookupFlags::FORCE_SIZE)?
        .load_icon()
        .ok()
}

pub(super) fn blank_pixbuf(size: i32) -> gdk_pixbuf::Pixbuf {
    let pixbuf = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, true, 8, size, size)
        .expect("pixbuf allocation cannot fail for small icons");
    pixbuf.fill(0xffffff00);
    pixbuf
}

pub(super) fn icon_name_for(entry: &FileEntry) -> &'static str {
    if entry.kind == EntryKind::Symlink && entry.is_directory {
        return "folder-symbolic";
    }
    if entry.kind == EntryKind::Symlink {
        return "emblem-symbolic-link";
    }
    if entry.is_directory {
        return "folder";
    }
    let extension = entry
        .path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" | "tif" | "tiff" | "ico"
        | "heic" | "heif" | "heics" | "heifs" | "avif" | "avifs" => "image-x-generic",
        "mp3" | "flac" | "ogg" | "wav" | "m4a" | "opus" | "aac" => "audio-x-generic",
        "mp4" | "mkv" | "avi" | "webm" | "mov" | "mpg" | "mpeg" => "video-x-generic",
        "pdf" => "application-pdf",
        "zip" | "tar" | "gz" | "xz" | "bz2" | "7z" | "rar" | "zst" => "package-x-generic",
        "txt" | "md" | "log" | "ini" | "conf" | "cfg" => "text-x-generic",
        "rs" | "c" | "h" | "cpp" | "py" | "js" | "ts" | "sh" | "html" | "css" | "json" | "toml"
        | "yaml" | "yml" => "text-x-generic",
        "deb" | "rpm" | "pkg" | "appimage" => "application-x-executable",
        _ => "text-x-generic",
    }
}

pub(super) fn folder_prefers_thumbnails(dir: &Path) -> bool {
    let pictures = std::env::var_os("XDG_PICTURES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join("Pictures"));
    if dir == pictures || dir.starts_with(&pictures) {
        return true;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut files = 0usize;
    let mut images = 0usize;
    for entry in entries.flatten().take(200) {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        files += 1;
        if crate::thumbs::is_image(&entry.path()) {
            images += 1;
        }
    }
    images >= 2 && images * 2 >= files
}

pub(super) fn type_description(entry: &FileEntry) -> String {
    match entry.kind {
        EntryKind::Directory => "Folder".to_owned(),
        EntryKind::Symlink if entry.is_directory => "Link to folder".to_owned(),
        EntryKind::Symlink => "Link".to_owned(),
        EntryKind::Other => "Special file".to_owned(),
        EntryKind::File => entry
            .path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| format!("{} file", extension.to_ascii_uppercase()))
            .unwrap_or_else(|| "File".to_owned()),
    }
}
