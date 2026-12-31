//! Minimal localisation for the GTK layer.
//!
//! English remains the source language (any string not in a catalog is
//! shown as-is). Other catalogs are keyed by the normalised locale from
//! `LC_ALL`/`LC_MESSAGES`/`LANG`/`LANGUAGE`, so e.g. `LANG=id_ID.UTF-8`
//! selects Indonesian. The table in `i18n/catalogs.rs` covers menus,
//! dialogs, Properties and Preferences.
//!
//! This is deliberately dependency-free (no gettext system headers or
//! compiled message catalogs to ship).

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
    let Some(column) = ["id", "de", "es", "fr", "pt", "ja"]
        .iter()
        .position(|known| *known == locale)
    else {
        return text;
    };
    catalogs::TABLE
        .iter()
        .find(|(english, _)| *english == text)
        .map_or(text, |(_, translations)| translations[column])
}

/// Translate a template, then put `values` where its `{}` are.
pub fn translate_args(template: &str, values: &[&dyn std::fmt::Display]) -> String {
    fill(translate(template), values)
}

fn fill(template: &str, values: &[&dyn std::fmt::Display]) -> String {
    let mut parts = template.split("{}");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for (index, part) in parts.enumerate() {
        if let Some(value) = values.get(index) {
            // Inserted text is never scanned for placeholders.
            out.push_str(&value.to_string());
        }
        out.push_str(part);
    }
    out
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

    /// Every string the interface asks to translate has a row, and no
    /// translation loses or gains an inserted value.
    #[test]
    fn catalog_is_complete_and_consistent() {
        let holes = |text: &str| text.matches("{}").count();
        for (english, translations) in catalogs::TABLE {
            for translation in translations {
                assert!(!translation.is_empty(), "{english}");
                assert_eq!(holes(translation), holes(english), "{english}");
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut pending = vec![root];
        let mut missing = Vec::new();
        while let Some(path) = pending.pop() {
            if path.is_dir() {
                pending.extend(std::fs::read_dir(path).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if path.ends_with("i18n.rs") || path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            for marker in ["tr(", "trf("] {
                for (at, _) in source.match_indices(marker) {
                    let before = source[..at].chars().next_back();
                    if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                        continue;
                    }
                    let rest = source[at + marker.len()..].trim_start();
                    let Some(literal) = rest.strip_prefix('"') else {
                        continue;
                    };
                    let key = &literal[..literal.find('"').unwrap()];
                    if !catalogs::TABLE.iter().any(|(english, _)| *english == key) {
                        missing.push(format!("{}: {key}", path.display()));
                    }
                }
            }
        }
        assert!(missing.is_empty(), "untranslated: {missing:#?}");
    }

    #[test]
    fn values_fill_placeholders_in_order() {
        assert_eq!(fill("{} of {}", &[&1, &"{}"]), "1 of {}");
    }
}
