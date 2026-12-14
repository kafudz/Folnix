//! Drag-and-drop target definitions and XDS direct-save helpers.

use std::{
    fs,
    path::{Path, PathBuf},
};

use gtk::{gdk, TargetEntry, TargetFlags};

use crate::bookmarks;

pub const URI_TARGET: &str = "text/uri-list";
pub const URI_INFO: u32 = 0;
pub const XDS_TARGET: &str = "XdndDirectSave0";
pub const XDS_INFO: u32 = 1;

pub fn drop_targets() -> [TargetEntry; 2] {
    [
        // No SAME_APP/OTHER_APP restriction: GtkTargetFlags are
        // conjunctive in gtk_drag_dest_find_target(), so combining them
        // would make this entry unmatchable for every drag.
        TargetEntry::new(URI_TARGET, TargetFlags::empty(), URI_INFO),
        TargetEntry::new(XDS_TARGET, TargetFlags::OTHER_APP, XDS_INFO),
    ]
}

/// Read the basename an XDS source suggests, from its window property.
pub fn xds_suggested_name(source: &gdk::Window) -> Option<String> {
    let atom = gdk::Atom::intern(XDS_TARGET);
    let text = gdk::Atom::intern("text/plain");
    let (_, _, bytes) = gdk::property_get(source, &atom, &text, 0, 1024, 0)?;
    let name = String::from_utf8(bytes).ok()?;
    let name = name.trim_end_matches('\0').to_owned();
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        None
    } else {
        Some(name)
    }
}

fn xds_set_target_path(source: &gdk::Window, chosen: &Path) {
    let atom = gdk::Atom::intern(XDS_TARGET);
    let text = gdk::Atom::intern("text/plain");
    let uri = bookmarks::path_to_uri(chosen);
    gdk::property_change(
        source,
        &atom,
        &text,
        8,
        gdk::PropMode::Replace,
        gdk::ChangeData::UChars(uri.as_bytes()),
    );
}

pub fn xds_clear_target(source: &gdk::Window) {
    let atom = gdk::Atom::intern(XDS_TARGET);
    let text = gdk::Atom::intern("text/plain");
    gdk::property_change(
        source,
        &atom,
        &text,
        8,
        gdk::PropMode::Replace,
        gdk::ChangeData::UChars(&[]),
    );
}

/// First non-existing path for `name` inside `dir` ("name (1).ext", ...).
pub fn free_dest_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if fs::symlink_metadata(&candidate).is_err() {
        return candidate;
    }
    let stem = Path::new(name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_owned());
    let extension = Path::new(name)
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_default();
    for index in 1..10_000u32 {
        let candidate = dir.join(format!("{stem} ({index}){extension}"));
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    candidate
}

/// Prepare an XDS direct-save drop into `dest_dir`: pick a free filename
/// from the source's suggestion and advertise its full URI on the source
/// window, before any data is requested.
pub fn xds_prepare(source: &gdk::Window, dest_dir: &Path) -> bool {
    if !dest_dir.is_dir() {
        return false;
    }
    let Some(name) = xds_suggested_name(source) else {
        return false;
    };
    let chosen = free_dest_path(dest_dir, &name);
    xds_set_target_path(source, &chosen);
    true
}

pub fn uri_targets() -> [TargetEntry; 1] {
    // No SAME_APP/OTHER_APP restriction: those flags are conjunctive in
    // gtk_drag_dest_find_target(), so combining them rejects every drag.
    [TargetEntry::new(URI_TARGET, TargetFlags::empty(), URI_INFO)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_targets_have_no_conjunctive_flag_restriction() {
        // Headless CI has no display: GTK cannot initialise and
        // TargetEntry::new asserts initialisation, so skip there.
        // Serialized with the other GTK-touching test (see
        // crate::GTK_TEST_LOCK): gtk-rs panics on init from a
        // second thread, so if GTK is already up, skip.
        let _guard = crate::GTK_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !crate::gtk_test_claim() || gtk::init().is_err() {
            return;
        }
        // Regression: SAME_APP|OTHER_APP together are conjunctive in
        // gtk_drag_dest_find_target(), making the target unmatchable and
        // silently breaking every drag. The URI target must carry no
        // such restriction.
        for entry in uri_targets() {
            assert_eq!(entry.target(), URI_TARGET);
            assert_eq!(entry.flags(), TargetFlags::empty());
            assert_eq!(entry.info(), URI_INFO);
        }
        let targets = drop_targets();
        assert_eq!(targets[0].target(), URI_TARGET);
        assert_eq!(targets[0].flags(), TargetFlags::empty());
        assert_eq!(targets[1].target(), XDS_TARGET);
        assert_eq!(targets[1].flags(), TargetFlags::OTHER_APP);
    }
}
