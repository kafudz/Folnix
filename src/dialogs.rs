//! Small modal dialogs shared across views.

use crate::i18n::{translate as tr, translate_args as trf};
use gtk::{
    prelude::*, Align, ApplicationWindow, DialogFlags, Entry, Label, Orientation, ResponseType,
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

/// The colour and picture of a pop-up.
#[derive(Debug, Clone, Copy)]
enum Tone {
    Question,
    Warning,
    Danger,
    Password,
    Info,
}

/// How a pop-up button looks: plain, the recommended one, or one that
/// destroys something.
const PLAIN: &str = "";
const SUGGESTED: &str = "suggested-action";
const DESTRUCTIVE: &str = "destructive-action";

/// The shared pop-up layout: a tinted icon beside a heading and an
/// explanation. Returns the dialog and the text column, for extra
/// widgets.
fn popup(
    parent: Option<&ApplicationWindow>,
    tone: Tone,
    heading: &str,
    body: &str,
    buttons: &[(&str, ResponseType, &str)],
) -> (gtk::Dialog, gtk::Box) {
    let dialog = gtk::Dialog::new();
    dialog.set_title("Folnix");
    dialog.set_modal(true);
    dialog.set_resizable(false);
    dialog.set_transient_for(parent);
    dialog.style_context().add_class("folnix-popup");
    for (label, response, style) in buttons {
        let button = dialog.add_button(label, *response);
        if !style.is_empty() {
            button.style_context().add_class(style);
        }
    }

    let (icon, class) = match tone {
        Tone::Question => ("dialog-question-symbolic", "question"),
        Tone::Warning => ("dialog-warning-symbolic", "warning"),
        Tone::Danger => ("user-trash-symbolic", "danger"),
        Tone::Password => ("dialog-password-symbolic", "question"),
        Tone::Info => ("help-about-symbolic", "question"),
    };
    let image = gtk::Image::from_icon_name(Some(icon), gtk::IconSize::Dialog);
    image.set_pixel_size(28);
    let badge = gtk::Box::new(Orientation::Vertical, 0);
    badge.style_context().add_class("folnix-badge");
    badge.style_context().add_class(class);
    badge.set_valign(Align::Start);
    badge.add(&image);

    let column = gtk::Box::new(Orientation::Vertical, 8);
    let text = |content: &str, class: &str| {
        let label = Label::new(Some(content));
        label.style_context().add_class(class);
        label.set_halign(Align::Start);
        label.set_xalign(0.0);
        label.set_line_wrap(true);
        label.set_line_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_max_width_chars(46);
        label.set_width_chars(34);
        column.add(&label);
    };
    text(heading, "folnix-title");
    if !body.is_empty() {
        text(body, "folnix-body");
    }

    let row = gtk::Box::new(Orientation::Horizontal, 16);
    row.style_context().add_class("folnix-popup-content");
    row.pack_start(&badge, false, false, 0);
    row.pack_start(&column, true, true, 0);
    dialog.content_area().add(&row);
    (dialog, column)
}

/// Show a pop-up and wait for one of its buttons.
fn run_popup(dialog: &gtk::Dialog, default: ResponseType) -> ResponseType {
    dialog.set_default_response(default);
    dialog.show_all();
    if let Some(button) = dialog.widget_for_response(default) {
        button.grab_focus();
    }
    let response = dialog.run();
    dialog.close();
    response
}

pub fn show_error(parent: Option<&ApplicationWindow>, message: &str) {
    let (dialog, _) = popup(
        parent,
        Tone::Warning,
        tr("Something went wrong"),
        message,
        &[(tr("Close"), ResponseType::Close, SUGGESTED)],
    );
    run_popup(&dialog, ResponseType::Close);
}

/// Ask before doing `action`. When it destroys data the button says so
/// in red, and Enter cancels.
pub fn confirm_dialog(
    parent: &ApplicationWindow,
    heading: &str,
    body: &str,
    action: &str,
    destructive: bool,
) -> bool {
    let (tone, style, default) = if destructive {
        (Tone::Danger, DESTRUCTIVE, ResponseType::Cancel)
    } else {
        (Tone::Question, SUGGESTED, ResponseType::Ok)
    };
    let (dialog, _) = popup(
        Some(parent),
        tone,
        heading,
        body,
        &[
            (tr("Cancel"), ResponseType::Cancel, PLAIN),
            (action, ResponseType::Ok, style),
        ],
    );
    run_popup(&dialog, default) == ResponseType::Ok
}

/// Ask whether existing destination names may be replaced. Returns `Skip`
/// when the non-conflicting transfers should still proceed, and `Cancel` when
/// the whole drop should be abandoned.
pub fn ask_replace_conflicts(parent: &ApplicationWindow, conflicts: &[PathBuf]) -> ConflictChoice {
    let names = conflict_names(conflicts);
    let shown = names.iter().take(4).cloned().collect::<Vec<_>>().join("\n");
    let remaining = names.len().saturating_sub(4);
    let count = conflicts.len();
    let heading = if count == 1 {
        trf("“{}” already exists", &[&shown])
    } else {
        trf("{} items already exist", &[&count])
    };
    let mut body = if count == 1 {
        tr("There is an item with that name in this folder.").to_owned()
    } else {
        shown
    };
    if remaining > 0 {
        body.push_str(&format!("\n{}", trf("…and {} more", &[&remaining])));
    }
    if conflicts.iter().any(|path| path.is_dir()) {
        body.push_str("\n\nReplacing a folder deletes everything that is in it now.");
    }

    let (dialog, _) = popup(
        Some(parent),
        Tone::Question,
        &heading,
        &body,
        &[
            (tr("Cancel"), ResponseType::Cancel, PLAIN),
            (tr("Skip"), ResponseType::No, PLAIN),
            (tr("Keep Both"), ResponseType::Apply, SUGGESTED),
            (tr("Replace"), ResponseType::Yes, DESTRUCTIVE),
        ],
    );
    compact(&dialog);
    // Default to the choice that changes nothing.
    match run_popup(&dialog, ResponseType::Cancel) {
        ResponseType::Yes => ConflictChoice::Replace,
        ResponseType::No => ConflictChoice::Skip,
        ResponseType::Apply => ConflictChoice::KeepBoth,
        _ => ConflictChoice::Cancel,
    }
}

/// The small card form of a pop-up, used for the replace question: no
/// title bar, a small icon and tight buttons. Escape still cancels.
fn compact(dialog: &gtk::Dialog) {
    fn shrink(widget: &gtk::Widget) {
        if let Some(image) = widget.downcast_ref::<gtk::Image>() {
            image.set_pixel_size(18);
        } else if let Some(label) = widget.downcast_ref::<Label>() {
            label.set_width_chars(30);
            label.set_max_width_chars(36);
        }
        if let Some(container) = widget.downcast_ref::<gtk::Container>() {
            container.children().iter().for_each(shrink);
        }
    }
    // Only the text row: the content area also holds the buttons.
    if let Some(row) = dialog.content_area().children().first() {
        shrink(row);
    }
    dialog.set_decorated(false);
    dialog.style_context().add_class("folnix-compact");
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
    let (dialog, column) = popup(
        Some(parent),
        Tone::Question,
        title,
        prompt,
        &[
            (tr("Cancel"), ResponseType::Cancel, PLAIN),
            (tr("OK"), ResponseType::Ok, SUGGESTED),
        ],
    );
    let entry = Entry::new();
    entry.set_text(initial);
    entry.set_activates_default(true);
    column.add(&entry);
    dialog.set_default_response(ResponseType::Ok);
    dialog.show_all();
    entry.grab_focus();
    let response = dialog.run();
    let text = entry.text().to_string();
    dialog.close();
    (response == ResponseType::Ok).then_some(text)
}

/// Prompt for an archive password. The input is hidden.
pub fn ask_password(parent: &ApplicationWindow, archive: &std::path::Path) -> Option<String> {
    let name = archive.file_name().unwrap_or(archive.as_os_str());
    let (dialog, column) = popup(
        Some(parent),
        Tone::Password,
        tr("Password required"),
        &trf(
            "“{}” is encrypted. Enter its password.",
            &[&name.to_string_lossy()],
        ),
        &[
            (tr("Cancel"), ResponseType::Cancel, PLAIN),
            (tr("Extract"), ResponseType::Ok, SUGGESTED),
        ],
    );
    let entry = Entry::new();
    entry.set_visibility(false);
    entry.set_input_purpose(gtk::InputPurpose::Password);
    entry.set_activates_default(true);
    column.add(&entry);
    dialog.set_default_response(ResponseType::Ok);
    dialog.show_all();
    entry.grab_focus();
    let response = dialog.run();
    let text = entry.text().to_string();
    dialog.close();
    (response == ResponseType::Ok).then_some(text)
}

/// The hamburger menu's tr("Credits") entry.
pub fn show_credits(parent: &ApplicationWindow) {
    let (dialog, _) = popup(
        Some(parent),
        Tone::Info,
        "Dadang Mahfud",
        "aka kafudz",
        &[(tr("Close"), ResponseType::Close, SUGGESTED)],
    );
    dialog.connect_response(|dialog, _| dialog.close());
    dialog.show_all();
}

/// An item failed during a copy or move: what now?
pub fn ask_failed_item(parent: &ApplicationWindow, message: &str) -> crate::transfer::Answer {
    use crate::transfer::Answer;
    let (dialog, _) = popup(
        Some(parent),
        Tone::Warning,
        tr("Could not copy an item"),
        message,
        &[
            (tr("Cancel"), ResponseType::Cancel, PLAIN),
            (tr("Skip All"), ResponseType::No, PLAIN),
            (tr("Skip"), ResponseType::Reject, PLAIN),
            (tr("Retry"), ResponseType::Yes, SUGGESTED),
        ],
    );
    match run_popup(&dialog, ResponseType::Yes) {
        ResponseType::Yes => Answer::Retry,
        ResponseType::Reject => Answer::Skip,
        ResponseType::No => Answer::SkipAll,
        _ => Answer::Cancel,
    }
}

/// Ask how to rename several items, previewing the result as the user
/// types. Returns the renames to make.
pub fn ask_batch_rename(
    parent: &ApplicationWindow,
    paths: &[PathBuf],
) -> Option<Vec<crate::batch_rename::Rename>> {
    use crate::batch_rename::{plan, Rename, Rule};
    use std::{cell::RefCell, rc::Rc};

    let title = trf("Rename {} items", &[&paths.len()]);
    let dialog = gtk::Dialog::with_buttons(
        Some(&title),
        Some(parent),
        DialogFlags::MODAL,
        &[
            (tr("Cancel"), ResponseType::Cancel),
            (tr("Rename"), ResponseType::Ok),
        ],
    );
    dialog.set_default_size(460, -1);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin(12);

    let replace = gtk::RadioButton::with_label(tr("Find and replace"));
    let number = gtk::RadioButton::with_label_from_widget(&replace, tr("Number them"));
    let modes = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    modes.add(&replace);
    modes.add(&number);
    content.add(&modes);

    let field = |placeholder: &str| {
        let entry = Entry::new();
        entry.set_placeholder_text(Some(placeholder));
        entry.set_activates_default(true);
        content.add(&entry);
        entry
    };
    let find = field(tr("Find"));
    let with = field(tr("Replace with"));
    let pattern = field(tr("Pattern, for example: Holiday ###"));

    let preview = Label::new(None);
    preview.set_halign(Align::Start);
    preview.set_xalign(0.0);
    preview.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    preview.set_max_width_chars(56);
    content.add(&preview);

    let planned = Rc::new(RefCell::new(Vec::<Rename>::new()));
    let update = {
        let (find, with, pattern) = (find.clone(), with.clone(), pattern.clone());
        let (number, preview) = (number.clone(), preview.clone());
        let planned = Rc::clone(&planned);
        let ok = dialog.widget_for_response(ResponseType::Ok);
        let paths = paths.to_vec();
        Rc::new(move || {
            let numbering = number.is_active();
            find.set_visible(!numbering);
            with.set_visible(!numbering);
            pattern.set_visible(numbering);
            let rule = if numbering {
                Rule::Number {
                    pattern: pattern.text().to_string(),
                    start: 1,
                }
            } else {
                Rule::Replace {
                    find: find.text().to_string(),
                    with: with.text().to_string(),
                }
            };
            let (renames, text) = match plan(&paths, &rule) {
                Ok(renames) => {
                    let name = |path: &std::path::Path| {
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned()
                    };
                    let mut lines: Vec<String> = renames
                        .iter()
                        .take(8)
                        .map(|(from, to)| format!("{}  →  {}", name(from), name(to)))
                        .collect();
                    if renames.len() > 8 {
                        lines.push(trf("…and {} more", &[&(renames.len() - 8)]));
                    }
                    if renames.is_empty() {
                        lines.push(tr("No names change yet").into());
                    }
                    (renames, lines.join("\n"))
                }
                Err(error) => (Vec::new(), error),
            };
            preview.set_text(&text);
            if let Some(ok) = &ok {
                ok.set_sensitive(!renames.is_empty());
            }
            *planned.borrow_mut() = renames;
        })
    };
    for entry in [&find, &with, &pattern] {
        let update = Rc::clone(&update);
        entry.connect_changed(move |_| update());
    }
    let refresh = Rc::clone(&update);
    number.connect_toggled(move |_| refresh());

    dialog.set_default_response(ResponseType::Ok);
    dialog.show_all();
    update();
    find.grab_focus();
    let response = dialog.run();
    let renames = planned.borrow().clone();
    dialog.close();
    (response == ResponseType::Ok && !renames.is_empty()).then_some(renames)
}

pub fn show_about(parent: &ApplicationWindow) {
    let dialog = gtk::Dialog::with_buttons(
        Some(tr("About")),
        Some(parent),
        DialogFlags::MODAL,
        &[(tr("Close"), ResponseType::Close)],
    );
    dialog.set_default_size(440, 360);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin(16);

    let title = Label::new(None);
    title.set_markup("<span size=\"x-large\" weight=\"bold\">Folnix</span>");
    title.set_halign(Align::Start);
    content.pack_start(&title, false, false, 0);

    let version = Label::new(Some(&trf(
        "Version {} — {}",
        &[&env!("CARGO_PKG_VERSION"), &env!("CARGO_PKG_DESCRIPTION")],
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

    let credits = Label::new(Some(tr("Credits: Dadang Mahfud aka kafudz")));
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
