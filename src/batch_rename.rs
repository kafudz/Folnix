//! Renaming several items at once: plan the new names, then apply them
//! all or none.

use crate::ops::{rename_noreplace, unique_sibling_path};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};

/// How the new names are formed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rule {
    /// Replace every occurrence of `find` in each name.
    Replace { find: String, with: String },
    /// Name the items from a pattern in which a run of `#` becomes their
    /// position, zero padded to its length. Extensions are kept.
    Number { pattern: String, start: u64 },
}

/// One item's old and new path.
pub type Rename = (PathBuf, PathBuf);

fn new_name(rule: &Rule, name: &str, is_dir: bool, index: u64) -> Result<String, String> {
    match rule {
        Rule::Replace { find, with } if find.is_empty() => {
            let _ = with;
            Ok(name.to_owned())
        }
        Rule::Replace { find, with } => Ok(name.replace(find.as_str(), with)),
        Rule::Number { pattern, start } => {
            let Some(first) = pattern.find('#') else {
                return Err("Put # in the pattern where the number goes".into());
            };
            let width = pattern[first..].chars().take_while(|&c| c == '#').count();
            let number = start.saturating_add(index);
            let mut out = format!(
                "{}{number:0width$}{}",
                &pattern[..first],
                &pattern[first + width..]
            );
            // A leading dot is a hidden file's name, not an extension.
            let extension = name.rfind('.').filter(|&at| at > 0 && !is_dir);
            if let Some(at) = extension {
                out.push_str(&name[at..]);
            }
            Ok(out)
        }
    }
}

/// The renames `rule` would make, leaving out unchanged items. Fails if
/// any name is unusable or would collide.
pub fn plan(paths: &[PathBuf], rule: &Rule) -> Result<Vec<Rename>, String> {
    for path in paths {
        if paths
            .iter()
            .any(|other| other != path && path.starts_with(other))
        {
            return Err("A selected item is inside another selected folder".into());
        }
    }
    let mut renames = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                format!(
                    "\"{}\" has a name that is not valid UTF-8; rename it on its own",
                    path.display()
                )
            })?;
        let is_dir = fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
        let renamed = new_name(rule, name, is_dir, index as u64)?;
        if renamed == name {
            continue;
        }
        if renamed.is_empty() || renamed == "." || renamed == ".." || renamed.contains(['/', '\0'])
        {
            return Err(format!("\"{renamed}\" is not a valid name"));
        }
        if renamed.len() > 255 {
            return Err("A new name would be too long".into());
        }
        renames.push((path.clone(), path.with_file_name(renamed)));
    }
    let sources: HashSet<&Path> = renames.iter().map(|(from, _)| from.as_path()).collect();
    let mut targets = HashSet::new();
    for (_, to) in &renames {
        let shown = to.file_name().unwrap_or_default().to_string_lossy();
        if !targets.insert(to.as_path()) {
            return Err(format!("Two items would be named \"{shown}\""));
        }
        // Taking the name of another item being renamed is fine.
        if !sources.contains(to.as_path()) && fs::symlink_metadata(to).is_ok() {
            return Err(format!("\"{shown}\" already exists"));
        }
    }
    Ok(renames)
}

/// Apply all renames, or none. Items first move to temporary names, so
/// swaps and chains work; nothing is ever overwritten.
pub fn apply(renames: &[Rename]) -> io::Result<()> {
    // (where it is now, where it came from), in the order moved.
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut step = |from: &Path, to: &Path| -> io::Result<()> {
        rename_noreplace(from, to)?;
        moved.push((to.to_path_buf(), from.to_path_buf()));
        Ok(())
    };
    let result: io::Result<()> = (|| {
        let mut staged = Vec::with_capacity(renames.len());
        for (from, to) in renames {
            let temporary = unique_sibling_path(from, "folnix-rename")?;
            step(from, &temporary)?;
            staged.push((temporary, to));
        }
        for (temporary, to) in staged {
            step(&temporary, to)?;
        }
        Ok(())
    })();
    let Err(error) = result else {
        return Ok(());
    };
    let stuck: Vec<String> = moved
        .iter()
        .rev()
        .filter(|(now, before)| rename_noreplace(now, before).is_err())
        .map(|(now, _)| now.display().to_string())
        .collect();
    let detail = if stuck.is_empty() {
        "no names were changed".to_owned()
    } else {
        format!("these could not be restored: {}", stuck.join(", "))
    };
    Err(io::Error::new(error.kind(), format!("{error}; {detail}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str, files: &[&str]) -> (PathBuf, Vec<PathBuf>) {
        let dir = std::env::temp_dir().join(format!("folnix-batch-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let paths = files
            .iter()
            .map(|file| {
                fs::write(dir.join(file), file).unwrap();
                dir.join(file)
            })
            .collect();
        (dir, paths)
    }

    #[test]
    fn numbering_pads_and_keeps_extensions() {
        let (dir, paths) = folder("num", &["b.jpg", "a.png", ".hidden"]);
        let rule = Rule::Number {
            pattern: "Trip ###".into(),
            start: 7,
        };
        let renames = plan(&paths, &rule).unwrap();
        let names: Vec<_> = renames
            .iter()
            .map(|(_, to)| to.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(names, ["Trip 007.jpg", "Trip 008.png", "Trip 009"]);
        apply(&renames).unwrap();
        assert_eq!(fs::read(dir.join("Trip 007.jpg")).unwrap(), b"b.jpg");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn chains_work_and_collisions_are_refused() {
        // "1" takes the name "11" is giving up.
        let (dir, paths) = folder("chain", &["1", "11", "other"]);
        let grow = Rule::Replace {
            find: "1".into(),
            with: "11".into(),
        };
        apply(&plan(&paths[..2], &grow).unwrap()).unwrap();
        assert_eq!(fs::read(dir.join("11")).unwrap(), b"1");
        assert_eq!(fs::read(dir.join("1111")).unwrap(), b"11");

        let taken = Rule::Replace {
            find: "1111".into(),
            with: "other".into(),
        };
        assert!(plan(&[dir.join("1111")], &taken).is_err());
        let same = Rule::Number {
            pattern: "x/#".into(),
            start: 1,
        };
        assert!(plan(&[dir.join("11")], &same).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failure_part_way_restores_every_name() {
        let (dir, paths) = folder("undo", &["a", "b"]);
        let renames = vec![
            (paths[0].clone(), dir.join("new-a")),
            (paths[1].clone(), dir.join("blocker")),
        ];
        // Appears after planning, as another program might.
        fs::write(dir.join("blocker"), b"keep").unwrap();
        assert!(apply(&renames).is_err());
        assert_eq!(fs::read(&paths[0]).unwrap(), b"a");
        assert_eq!(fs::read(&paths[1]).unwrap(), b"b");
        assert_eq!(fs::read(dir.join("blocker")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        fs::remove_dir_all(dir).unwrap();
    }
}
