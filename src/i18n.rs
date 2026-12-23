//! Minimal localisation for the GTK layer.
//!
//! English remains the source language (any string not in a catalog is
//! shown as-is). Other catalogs are keyed by the normalised locale from
//! `LC_ALL`/`LC_MESSAGES`/`LANG`/`LANGUAGE`, so e.g. `LANG=id_ID.UTF-8`
//! selects Indonesian. The catalogs cover the shared menu and toolbar
//! strings created through `menu_item`/`toolbar_button`; adding a
//! language means adding a column to `i18n/catalogs.rs` (or, for `id` and
//! `de`, a match arm here).
//!
//! This is deliberately dependency-free (no gettext system headers or
//! compiled message catalogs to ship), at the cost of not covering
//! every label in the preferences dialog yet.

mod catalogs;

use std::sync::OnceLock;

/// Normalised language subtag for a locale string:
/// `"id_ID.UTF-8"` -> `"id"`, `"de_DE@euro"` -> `"de"`, `""` -> `"en"`.
pub fn normalize_locale(raw: &str) -> String {
    let language = raw
        .split([';', ','])
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let primary = language
        .split(['_', '-', '.', '@'])
        .next()
        .unwrap_or("")
        .trim()
        .to_owned();
    if primary.is_empty() {
        "en".to_owned()
    } else {
        primary
    }
}

pub(crate) fn current_locale() -> &'static str {
    static LOCALE: OnceLock<String> = OnceLock::new();
    LOCALE.get_or_init(|| {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
            if let Ok(value) = std::env::var(var) {
                let normalized = normalize_locale(&value);
                if normalized != "en" {
                    return normalized;
                }
            }
        }
        "en".to_owned()
    })
}

/// Translate `text` using the process locale.
pub fn translate(text: &str) -> &str {
    translate_with(current_locale(), text)
}

/// Translate `text` for an explicit locale code (`"id"`, `"de"`, ...).
/// Unknown locales and strings fall through to the English source text.
pub fn translate_with<'a>(locale: &str, text: &'a str) -> &'a str {
    match locale {
        "id" => match text {
            "About" => "Tentang",
            "Applications" => "Aplikasi",
            "Add Bookmark" => "Tambah Marka",
            "Back" => "Kembali",
            "Back (Alt+Left)" => "Kembali (Alt+Left)",
            "Find files (Ctrl+F)" => "Cari berkas (Ctrl+F)",
            "Forward (Alt+Right)" => "Maju (Alt+Right)",
            "Menu" => "Menu",
            "Up (Alt+Up)" => "Naik (Alt+Up)",
            "Close Tab" => "Tutup Tab",
            "Close Pane" => "Tutup Panel",
            "Close pane" => "Tutup panel",
            "Connect to Remote Folder…" => "Sambungkan ke Folder Jarak Jauh…",
            "Copy" => "Salin",
            "Copy Path" => "Salin Path",
            "Copy Path as URI" => "Salin Path sebagai URI",
            "Cut" => "Potong",
            "Delete" => "Hapus",
            "Delete Permanently" => "Hapus Permanen",
            "Delete Permanently…" => "Hapus Permanen…",
            "Empty Trash" => "Kosongkan Tempat Sampah",
            "Dual Pane" => "Panel Ganda",
            "Find Files…" => "Cari Berkas…",
            "Forward" => "Maju",
            "Mount" => "Pasang",
            "Move to Trash" => "Pindahkan ke Tempat Sampah",
            "New File…" => "Berkas Baru…",
            "New Folder…" => "Folder Baru…",
            "Open" => "Buka",
            "Open in New Tab" => "Buka di Tab Baru",
            "Copy to Other Pane" => "Salin ke Panel Lain",
            "Move to Other Pane" => "Pindahkan ke Panel Lain",
            "Open in New Pane" => "Buka di Panel Baru",
            "Open in New Window" => "Buka di Jendela Baru",
            "Open in Terminal" => "Buka di Terminal",
            "Other Application…" => "Aplikasi Lain…",
            "Paste" => "Tempel",
            "Preferences" => "Preferensi",
            "Properties" => "Properti",
            "Quit" => "Keluar",
            "Reload" => "Muat Ulang",
            "Reload (F5)" => "Muat Ulang (F5)",
            "Rename…" => "Ubah Nama…",
            "Restore from Trash" => "Pulihkan dari Tempat Sampah",
            "Safely Remove" => "Lepaskan dengan Aman",
            "Search" => "Cari",
            "Select All" => "Pilih Semua",
            "Show Hidden Files" => "Tampilkan Berkas Tersembunyi",
            "Show Side Pane" => "Tampilkan Panel Samping",
            "Sort By" => "Urutkan Menurut",
            "Unmount" => "Lepaskan",
            "Up" => "Naik",
            _ => text,
        },
        "de" => match text {
            "About" => "Info",
            "Applications" => "Anwendungen",
            "Add Bookmark" => "Lesezeichen hinzufügen",
            "Back" => "Zurück",
            "Back (Alt+Left)" => "Zurück (Alt+Left)",
            "Find files (Ctrl+F)" => "Dateien suchen (Ctrl+F)",
            "Forward (Alt+Right)" => "Vorwärts (Alt+Right)",
            "Menu" => "Menü",
            "Up (Alt+Up)" => "Nach oben (Alt+Up)",
            "Close Tab" => "Tab schließen",
            "Close Pane" => "Bereich schließen",
            "Close pane" => "Bereich schließen",
            "Connect to Remote Folder…" => "Mit entferntem Ordner verbinden…",
            "Copy" => "Kopieren",
            "Copy Path" => "Pfad kopieren",
            "Copy Path as URI" => "Pfad als URI kopieren",
            "Cut" => "Ausschneiden",
            "Delete" => "Löschen",
            "Delete Permanently" => "Endgültig löschen",
            "Delete Permanently…" => "Endgültig löschen…",
            "Empty Trash" => "Papierkorb leeren",
            "Dual Pane" => "Zwei Bereiche",
            "Find Files…" => "Dateien suchen…",
            "Forward" => "Vorwärts",
            "Mount" => "Einhängen",
            "Move to Trash" => "In den Papierkorb verschieben",
            "New File…" => "Neue Datei…",
            "New Folder…" => "Neuer Ordner…",
            "Open" => "Öffnen",
            "Open in New Tab" => "In neuem Tab öffnen",
            "Copy to Other Pane" => "In anderen Bereich kopieren",
            "Move to Other Pane" => "In anderen Bereich verschieben",
            "Open in New Pane" => "In neuem Bereich öffnen",
            "Open in New Window" => "In neuem Fenster öffnen",
            "Open in Terminal" => "Im Terminal öffnen",
            "Other Application…" => "Andere Anwendung…",
            "Paste" => "Einfügen",
            "Preferences" => "Einstellungen",
            "Properties" => "Eigenschaften",
            "Quit" => "Beenden",
            "Reload" => "Neu laden",
            "Reload (F5)" => "Neu laden (F5)",
            "Rename…" => "Umbenennen…",
            "Restore from Trash" => "Aus Papierkorb wiederherstellen",
            "Safely Remove" => "Sicher entfernen",
            "Search" => "Suchen",
            "Select All" => "Alles auswählen",
            "Show Hidden Files" => "Verborgene Dateien anzeigen",
            "Show Side Pane" => "Seitenbereich anzeigen",
            "Sort By" => "Sortieren nach",
            "Unmount" => "Aushängen",
            "Up" => "Nach oben",
            _ => text,
        },
        "es" => catalogs::lookup(&catalogs::ES, text),
        "fr" => catalogs::lookup(&catalogs::FR, text),
        "pt" => catalogs::lookup(&catalogs::PT, text),
        "ja" => catalogs::lookup(&catalogs::JA, text),
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_normalisation() {
        assert_eq!(normalize_locale("id_ID.UTF-8"), "id");
        assert_eq!(normalize_locale("de_DE@euro"), "de");
        assert_eq!(normalize_locale("en_US.UTF-8"), "en");
        assert_eq!(normalize_locale("fr-FR"), "fr");
        assert_eq!(normalize_locale(""), "en");
        assert_eq!(normalize_locale("id_ID.UTF-8:en_US"), "id");
    }

    #[test]
    fn catalogs_translate_known_strings_only() {
        assert_eq!(translate_with("id", "Open"), "Buka");
        assert_eq!(translate_with("de", "Paste"), "Einfügen");
        assert_eq!(translate_with("en", "Open"), "Open");
        assert_eq!(translate_with("fr", "Open"), "Ouvrir");
        assert_eq!(translate_with("zz", "Open"), "Open");
        assert_eq!(translate_with("id", "No Such String"), "No Such String");
        assert_eq!(translate_with("ja", "No Such String"), "No Such String");
    }
}
