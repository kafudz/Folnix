//! The user's custom actions in the context menu.

use super::*;
use crate::custom_actions::{actions_dir, load, Selected};

impl BrowserPage {
    /// Append the actions that fit the current selection.
    pub(super) fn append_custom_actions(&self, menu: &gtk::Menu) {
        let paths = self.selected_paths();
        let actions = load(&actions_dir(&glib::user_data_dir()));
        if actions.is_empty() || paths.is_empty() {
            return;
        }
        let selection: Vec<Selected> = paths
            .iter()
            .map(|path| Selected {
                path: path.clone(),
                mime: if path.is_dir() {
                    "inode/directory".to_owned()
                } else {
                    gtk::gio::content_type_guess(Some(path), &[]).0.to_string()
                },
            })
            .collect();
        let fitting: Vec<_> = actions
            .into_iter()
            .filter(|action| action.applies_to(&selection))
            .collect();
        if fitting.is_empty() {
            return;
        }
        menu.append(&gtk::SeparatorMenuItem::new());
        for action in fitting {
            // Not translated, and `_` is not a shortcut marker.
            let item = gtk::MenuItem::with_label(&action.name);
            let (window, paths) = (self.window.clone(), paths.clone());
            item.connect_activate(move |_| {
                if let Err(error) = action.run(&paths) {
                    crate::dialogs::show_error(
                        Some(&window),
                        &format!("Cannot run \"{}\": {error}", action.name),
                    );
                }
            });
            menu.append(&item);
        }
    }
}
