//! Preferences dialog.

use super::*;
use crate::i18n::translate as tr;

pub(super) fn show_preferences_dialog(state: &AppState, parent: Option<&ApplicationWindow>) {
    let fallback = state.last_window().map(|window| window.window.clone());
    let parent = parent.or(fallback.as_ref());
    let dialog = gtk::Dialog::with_buttons(
        Some(tr("Preferences")),
        parent,
        DialogFlags::MODAL,
        &[(tr("Close"), ResponseType::Close)],
    );
    dialog.set_default_size(440, 460);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin(12);

    let config = state.config.borrow();
    let hidden = gtk::CheckButton::with_label(tr("Show hidden files"));
    hidden.set_active(
        state
            .last_window()
            .and_then(|window| window.active_page())
            .map(|page| page.hidden.get())
            .unwrap_or(false),
    );
    let use_trash = gtk::CheckButton::with_label(tr("Move deleted files to Trash"));
    use_trash.set_active(config.use_trash);
    let confirm_delete = gtk::CheckButton::with_label(tr("Ask before deleting"));
    confirm_delete.set_active(config.confirm_delete);
    let single_click = gtk::CheckButton::with_label(tr("Open items with a single click"));
    single_click.set_active(config.single_click);
    let show_sidebar = gtk::CheckButton::with_label(tr("Show side pane"));
    show_sidebar.set_active(config.show_side_pane);
    let show_toolbar = gtk::CheckButton::with_label(tr("Show toolbar buttons"));
    show_toolbar.set_active(config.show_toolbar);
    let show_location = gtk::CheckButton::with_label(tr("Show location bar"));
    show_location.set_active(config.show_location_bar);
    let show_status = gtk::CheckButton::with_label(tr("Show status bar"));
    show_status.set_active(config.show_statusbar);
    let dual_pane = gtk::CheckButton::with_label(tr("Dual Pane"));
    dual_pane.set_active(
        state
            .last_window()
            .map(|window| window.dual.get())
            .unwrap_or(false),
    );
    let remember = gtk::CheckButton::with_label(tr("Remember last state"));
    remember.set_active(config.remember_state);
    remember.set_tooltip_text(Some(tr(
        "Reopen the last tabs, panes, hidden files and window size at the next launch",
    )));
    // Side pane content: places list or folder tree (the tree loads
    // lazily as rows expand).
    let pane_heading = Label::new(Some(tr("Side Pane")));
    pane_heading.set_halign(Align::Start);
    pane_heading.style_context().add_class("dim-label");
    let pane_places = gtk::RadioButton::with_label(tr("Places"));
    let pane_tree = gtk::RadioButton::with_label_from_widget(&pane_places, tr("Folder Tree"));
    pane_places.set_active(config.side_pane_mode != SidePaneMode::DirectoryTree);
    pane_tree.set_active(config.side_pane_mode == SidePaneMode::DirectoryTree);

    let show_tabs = gtk::CheckButton::with_label(tr("Always show tab bar"));
    show_tabs.set_active(config.show_tabs);
    for button in [
        &remember,
        &hidden,
        &use_trash,
        &confirm_delete,
        &single_click,
        &show_sidebar,
        &dual_pane,
        &show_toolbar,
        &show_location,
        &show_status,
        &show_tabs,
    ] {
        content.add(button);
    }
    content.add(&pane_heading);
    content.add(&pane_places);
    content.add(&pane_tree);
    // View mode: default for new tabs and applied to open pages on Close.
    content.add(&gtk::Separator::new(Orientation::Horizontal));
    let view_heading = Label::new(Some(tr("View Mode")));
    view_heading.set_halign(Align::Start);
    view_heading.style_context().add_class("dim-label");
    content.add(&view_heading);
    let current_mode = state
        .last_window()
        .and_then(|window| window.active_page())
        .map(|page| page.view_mode.get())
        .unwrap_or(config.view_mode);
    let mut view_radios: Vec<gtk::RadioButton> = Vec::new();
    let mut view_group: Option<gtk::RadioButton> = None;
    for (label, mode) in [
        (tr("Icon View"), ViewMode::Icon),
        (tr("Compact View"), ViewMode::Compact),
        (tr("Detailed List"), ViewMode::Detailed),
        (tr("Thumbnails"), ViewMode::Thumbnail),
    ] {
        let radio = match &view_group {
            Some(group) => gtk::RadioButton::with_label_from_widget(group, label),
            None => gtk::RadioButton::with_label(label),
        };
        if view_group.is_none() {
            view_group = Some(radio.clone());
        }
        radio.set_active(current_mode == mode);
        content.add(&radio);
        view_radios.push(radio);
    }
    let selected_view_mode = move |radios: &[gtk::RadioButton]| {
        for (radio, mode) in radios.iter().zip([
            ViewMode::Icon,
            ViewMode::Compact,
            ViewMode::Detailed,
            ViewMode::Thumbnail,
        ]) {
            if radio.is_active() {
                return mode;
            }
        }
        ViewMode::Icon
    };

    // Sort order for open pages.
    let current_sort = state
        .last_window()
        .and_then(|window| window.active_page())
        .map(|page| page.sort.get())
        .unwrap_or(config.sort);
    let sort_row = gtk::Box::new(Orientation::Horizontal, 8);
    let sort_label = Label::new(Some(tr("Sort by:")));
    sort_label.set_halign(Align::Start);
    let sort_combo = gtk::ComboBoxText::new();
    for label in [tr("Name"), tr("Type"), tr("Size"), tr("Modified")] {
        sort_combo.append_text(label);
    }
    sort_combo.set_active(Some(match current_sort.field {
        SortField::Name => 0,
        SortField::Type => 1,
        SortField::Size => 2,
        SortField::Modified => 3,
    }));
    let ascending = gtk::CheckButton::with_label(tr("Ascending"));
    ascending.set_active(current_sort.ascending);
    sort_row.pack_start(&sort_label, false, false, 0);
    sort_row.pack_start(&sort_combo, false, false, 0);
    sort_row.pack_start(&ascending, false, false, 0);
    content.add(&sort_row);
    content.add(&gtk::Separator::new(Orientation::Horizontal));

    let terminal_row = gtk::Box::new(Orientation::Horizontal, 8);
    let terminal_label = Label::new(Some(tr("Terminal:")));
    let terminal_entry = Entry::new();
    terminal_entry.set_text(&config.terminal_command);
    terminal_entry.set_placeholder_text(Some(tr("Auto-detect (e.g. st-rust)")));
    terminal_entry.set_hexpand(true);
    terminal_row.pack_start(&terminal_label, false, false, 0);
    terminal_row.pack_start(&terminal_entry, true, true, 0);
    content.add(&terminal_row);

    let note = Label::new(Some(tr(
        "These preferences are stored in the current Folnix profile.",
    )));
    note.set_line_wrap(true);
    note.set_halign(Align::Start);
    note.style_context().add_class("dim-label");
    content.add(&note);
    drop(config);

    dialog.show_all();
    dialog.run();
    let mut config = state.config.borrow_mut();
    config.remember_state = remember.is_active();
    config.use_trash = use_trash.is_active();
    config.confirm_delete = confirm_delete.is_active();
    config.single_click = single_click.is_active();
    config.show_side_pane = show_sidebar.is_active();
    config.show_toolbar = show_toolbar.is_active();
    config.show_location_bar = show_location.is_active();
    config.show_statusbar = show_status.is_active();
    config.show_tabs = show_tabs.is_active();
    config.side_pane_mode = if pane_tree.is_active() {
        SidePaneMode::DirectoryTree
    } else {
        SidePaneMode::Places
    };
    config.terminal_command = terminal_entry.text().trim().to_owned();
    let view_mode = selected_view_mode(&view_radios);
    config.view_mode = view_mode;
    let sort_field = match sort_combo.active().unwrap_or(0) {
        1 => SortField::Type,
        2 => SortField::Size,
        3 => SortField::Modified,
        _ => SortField::Name,
    };
    let new_sort = SortOptions {
        field: sort_field,
        ascending: ascending.is_active(),
        directories_first: config.sort.directories_first,
    };
    config.sort = new_sort;
    drop(config);
    dialog.close();
    state.save_config();

    for window in state.windows.borrow().clone() {
        window.set_dual_pane(dual_pane.is_active());
        window.apply_config_visibility();
        for page in window.all_pages() {
            page.set_hidden(hidden.is_active());
            page.set_sort(new_sort);
            page.set_view_mode(view_mode);
        }
    }
}
