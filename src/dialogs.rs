//! Small modal dialogs shared across views.

use gtk::{
    prelude::*, Align, ApplicationWindow, DialogFlags, Entry, Label, MessageDialog, MessageType,
    Orientation, ResponseType,
};

use std::path::PathBuf;

#[derive(Debug)]
pub enum ConflictChoice {
    Replace,
    Skip,
    Cancel,
    /// Keep the existing item and give the new one another name.
    KeepBoth,
}

pub fn show_error(parent: Option<&ApplicationWindow>, message: &str) {
    let dialog = MessageDialog::new(
        parent,
        DialogFlags::MODAL,
        MessageType::Error,
        gtk::ButtonsType::Close,
        message,
    );
    dialog.set_title("Folnix");
    dialog.run();
    dialog.close();
}

pub fn confirm_dialog(parent: &ApplicationWindow, message: &str) -> bool {
    let dialog = MessageDialog::new(
        Some(parent),
        DialogFlags::MODAL,
        MessageType::Question,
        gtk::ButtonsType::Cancel,
        message,
    );
    dialog.set_title("Folnix");
    dialog.add_button("Continue", ResponseType::Ok);
    dialog.set_default_response(ResponseType::Ok);
    let response = dialog.run();
    dialog.close();
    response == ResponseType::Ok
}

/// Ask whether existing destination names may be replaced. Returns `Skip`
/// when the non-conflicting transfers should still proceed, and `Cancel` when
/// the whole drop should be abandoned.
pub fn ask_replace_conflicts(parent: &ApplicationWindow, conflicts: &[PathBuf]) -> ConflictChoice {
    let names = conflict_names(conflicts);
    let shown = names.iter().take(8).cloned().collect::<Vec<_>>().join("\n");
    let remaining = names.len().saturating_sub(8);
    let count = conflicts.len();
    let mut message = if count == 1 {
        format!("“{}” already exists in this folder.\n\nReplace it?", shown)
    } else {
        format!("{count} items already exist in this folder:\n\n{shown}")
    };
    if remaining > 0 {
        message.push_str(&format!("\n…and {remaining} more"));
    }
    if count > 1 {
        message.push_str("\n\nReplace them?");
    }
    if conflicts.iter().any(|path| path.is_dir()) {
        message.push_str("\n\nReplacing a folder deletes everything that is in it now.");
    }

    let dialog = MessageDialog::new(
        Some(parent),
        DialogFlags::MODAL,
        MessageType::Question,
        gtk::ButtonsType::None,
        message.as_str(),
    );
    dialog.set_title("Replace existing items?");
    dialog.add_button("Cancel", ResponseType::Cancel);
    dialog.add_button("Skip", ResponseType::No);
    dialog.add_button("Keep Both", ResponseType::Apply);
    dialog.add_button("Replace", ResponseType::Yes);
    // Default to the non-destructive choice.
    dialog.set_default_response(ResponseType::Cancel);
    let response = dialog.run();
    dialog.close();
    match response {
        ResponseType::Yes => ConflictChoice::Replace,
        ResponseType::No => ConflictChoice::Skip,
        ResponseType::Apply => ConflictChoice::KeepBoth,
        _ => ConflictChoice::Cancel,
    }
}

fn conflict_names(conflicts: &[PathBuf]) -> Vec<String> {
    let mut names: Vec<String> = conflicts
        .iter()
        .map(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
                .replace(|c: char| c.is_control(), " ")
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

pub fn ask_text(
    parent: &ApplicationWindow,
    title: &str,
    prompt: &str,
    initial: &str,
) -> Option<String> {
    let dialog = gtk::Dialog::with_buttons(
        Some(title),
        Some(parent),
        DialogFlags::MODAL,
        &[("Cancel", ResponseType::Cancel), ("OK", ResponseType::Ok)],
    );
    dialog.set_default_size(360, 100);
    let content = dialog.content_area();
    let label = Label::new(Some(prompt));
    label.set_halign(Align::Start);
    let entry = Entry::new();
    entry.set_text(initial);
    entry.set_activates_default(true);
    entry.select_region(0, -1);
    content.add(&label);
    content.add(&entry);
    dialog.show_all();
    dialog.set_default_response(ResponseType::Ok);
    let response = dialog.run();
    let text = entry.text().to_string();
    dialog.close();
    if response == ResponseType::Ok {
        Some(text)
    } else {
        None
    }
}

/// Prompt for an archive password. The input is hidden.
pub fn ask_password(parent: &ApplicationWindow, archive: &std::path::Path) -> Option<String> {
    let dialog = gtk::Dialog::with_buttons(
        Some("Password required"),
        Some(parent),
        DialogFlags::MODAL,
        &[
            ("Cancel", ResponseType::Cancel),
            ("Extract", ResponseType::Ok),
        ],
    );
    dialog.set_default_size(360, 100);
    let content = dialog.content_area();
    let name = archive.file_name().unwrap_or(archive.as_os_str());
    let label = Label::new(Some(&format!(
        "“{}” is encrypted. Enter its password:",
        name.to_string_lossy()
    )));
    label.set_halign(Align::Start);
    label.set_line_wrap(true);
    let entry = Entry::new();
    entry.set_visibility(false);
    entry.set_input_purpose(gtk::InputPurpose::Password);
    entry.set_activates_default(true);
    content.add(&label);
    content.add(&entry);
    dialog.show_all();
    dialog.set_default_response(ResponseType::Ok);
    let response = dialog.run();
    let text = entry.text().to_string();
    dialog.close();
    (response == ResponseType::Ok).then_some(text)
}

/// The hamburger menu's "Credits" entry.
pub fn show_credits(parent: &ApplicationWindow) {
    let dialog = gtk::Dialog::with_buttons(
        Some("Credits"),
        Some(parent),
        DialogFlags::MODAL,
        &[("Close", ResponseType::Close)],
    );
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin(16);
    let name = Label::new(None);
    name.set_markup("<span size=\"large\" weight=\"bold\">Dadang Mahfud</span>");
    let alias = Label::new(Some("aka kafudz"));
    alias.style_context().add_class("dim-label");
    content.add(&name);
    content.add(&alias);
    dialog.set_default_size(260, -1);
    dialog.connect_response(|dialog, _| dialog.close());
    dialog.show_all();
}

/// An item failed during a copy or move: what now?
pub fn ask_failed_item(parent: &ApplicationWindow, message: &str) -> crate::transfer::Answer {
    use crate::transfer::Answer;
    let dialog = MessageDialog::new(
        Some(parent),
        DialogFlags::MODAL,
        MessageType::Warning,
        gtk::ButtonsType::None,
        message,
    );
    dialog.set_title("Could not copy an item");
    dialog.add_button("Cancel", ResponseType::Cancel);
    dialog.add_button("Skip All", ResponseType::No);
    dialog.add_button("Skip", ResponseType::Reject);
    dialog.add_button("Retry", ResponseType::Yes);
    dialog.set_default_response(ResponseType::Yes);
    let response = dialog.run();
    dialog.close();
    match response {
        ResponseType::Yes => Answer::Retry,
        ResponseType::Reject => Answer::Skip,
        ResponseType::No => Answer::SkipAll,
        _ => Answer::Cancel,
    }
}

pub fn show_about(parent: &ApplicationWindow) {
    let dialog = gtk::Dialog::with_buttons(
        Some("About"),
        Some(parent),
        DialogFlags::MODAL,
        &[("Close", ResponseType::Close)],
    );
    dialog.set_default_size(440, 360);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin(16);

    let title = Label::new(None);
    title.set_markup("<span size=\"x-large\" weight=\"bold\">Folnix</span>");
    title.set_halign(Align::Start);
    content.pack_start(&title, false, false, 0);

    let version = Label::new(Some(&format!(
        "Version {} — {}",
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_DESCRIPTION")
    )));
    version.set_halign(Align::Start);
    version.set_line_wrap(true);
    version.set_width_chars(56);
    version.style_context().add_class("dim-label");
    content.pack_start(&version, false, false, 0);

    content.pack_start(
        &gtk::Separator::new(Orientation::Horizontal),
        false,
        false,
        0,
    );

    let credits = Label::new(Some("Credits: Dadang Mahfud aka kafudz"));
    credits.set_halign(Align::Start);
    credits.set_line_wrap(true);
    credits.set_width_chars(56);
    credits.set_selectable(true);
    content.pack_start(&credits, false, false, 0);

    let license = Label::new(Some(&format!(
        "License: {}\n\nThis program is free software; you can redistribute it and/or modify it \
         under the terms of the GNU General Public License as published by the Free Software \
         Foundation; either version 2 of the License, or (at your option) any later version.",
        env!("CARGO_PKG_LICENSE")
    )));
    license.set_halign(Align::Start);
    license.set_line_wrap(true);
    license.set_width_chars(56);
    license.set_selectable(true);
    license.style_context().add_class("dim-label");
    content.pack_start(&license, false, false, 0);

    dialog.connect_response(|dialog, _| dialog.close());
    dialog.show_all();
}
