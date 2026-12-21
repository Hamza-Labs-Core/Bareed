//! Clears the start folders of engine processes that a Bareed which was
//! ended did not remove. Only Bareed's own side runs this, never an engine
//! process, whose own file (`child.rs`) touches no file at all.
use std::path::Path;
use std::time::Duration;

/// Folders left behind when Bareed was ended before it could remove them,
/// each with the container's leave to read it: removed, once in every run,
/// before the first engine process starts. One that an engine process of
/// another Bareed is still in cannot be removed on Windows, and stays; one
/// newer than `age` stays too, as its process may be about to start.
pub fn sweep(within: &Path, prefix: &str, age: Duration) {
    let Ok(folders) = std::fs::read_dir(within) else { return };
    for folder in folders.flatten() {
        let named = folder.file_name().to_str().is_some_and(|name| name.starts_with(prefix));
        // A folder of that name, not a link to somewhere else.
        let old = || {
            let made = folder.metadata().and_then(|about| about.modified());
            made.is_ok_and(|made| made.elapsed().is_ok_and(|since| since >= age))
        };
        if named && folder.file_type().is_ok_and(|kind| kind.is_dir()) && old() {
            let _ = std::fs::remove_dir_all(folder.path());
        }
    }
}

/// The names of the folders in `within` that start with `prefix`.
pub fn named(within: &Path, prefix: &str) -> Vec<String> {
    let Ok(folders) = std::fs::read_dir(within) else { return Vec::new() };
    let names = folders.flatten().filter_map(|folder| folder.file_name().into_string().ok());
    names.filter(|name| name.get(..prefix.len()).is_some_and(|start| start.eq_ignore_ascii_case(prefix))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_left_behind_are_removed_and_nothing_else_is() {
        let temp = tempfile::tempdir().unwrap();
        let left = temp.path().join("bareed-viewer-left");
        let other = temp.path().join("bareed-other");
        let file = temp.path().join("bareed-viewer-file");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&other).unwrap();
        std::fs::write(&file, b"kept").unwrap();
        // One just made may be another Bareed's, about to be used.
        sweep(temp.path(), "bareed-viewer-", Duration::from_secs(60));
        assert!(left.exists());
        sweep(temp.path(), "bareed-viewer-", Duration::ZERO);
        assert!(!left.exists());
        assert!(other.exists() && file.exists());
    }
}
