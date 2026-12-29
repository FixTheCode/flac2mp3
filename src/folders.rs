//! Finds the FLAC files in what was dropped or picked, including all the folders inside a folder.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, PartialEq)]
pub struct Found {
    pub flacs: Vec<PathBuf>,
    /// Files that were given by name but aren't FLAC.
    pub ignored: usize,
    /// Folders, or entries in one, that could not be read.
    pub unreadable: usize,
}

pub fn find(paths: Vec<PathBuf>) -> Found {
    let mut found = Found::default();
    for path in paths {
        if path.is_dir() {
            walk(path, &mut found);
        } else if is_flac_name(&path) {
            found.flacs.push(path);
        } else {
            found.ignored += 1;
        }
    }
    found
}

/// Adds in name order, with the files of a folder before its subfolders.
///
/// Links to files are followed. Links to folders are not, because they can lead back to a folder
/// that contains them, and the walk would never end.
fn walk(folder: PathBuf, found: &mut Found) {
    let mut waiting = vec![folder];

    while let Some(folder) = waiting.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            found.unreadable += 1;
            continue;
        };

        let mut files = Vec::new();
        let mut subfolders = Vec::new();
        for entry in entries {
            let Ok((path, kind)) = entry.and_then(|entry| Ok((entry.path(), entry.file_type()?)))
            else {
                found.unreadable += 1;
                continue;
            };

            if kind.is_dir() {
                subfolders.push(path);
            } else if is_flac_name(&path) && (kind.is_file() || path.is_file()) {
                files.push(path);
            }
        }

        files.sort_by_cached_key(|path| sort_name(path));
        found.flacs.extend(files);

        // the last one is taken first, so put them in reverse
        subfolders.sort_by_cached_key(|path| std::cmp::Reverse(sort_name(path)));
        waiting.extend(subfolders);
    }
}

fn is_flac_name(path: &Path) -> bool {
    // macOS keeps extra data in files such as "._song.flac" on USB sticks and network drives.
    // they hold no audio
    let is_mac_data =
        path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("._"));

    !is_mac_data && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("flac"))
}

fn sort_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::tests::TestFolder;

    #[test]
    fn finds_flacs_at_every_depth_in_name_order() {
        let folder = TestFolder::new("folders");
        for name in ["b/2.flac", "b/1.FLAC", "A/disc 1/x.flac", "A/z.flac", "loose.flac"] {
            folder.add(name, b"");
        }
        for name in ["cover.jpg", "song.mp3", "._song.flac", "flac"] {
            folder.add(name, b"");
        }

        let found = find(vec![folder.0.clone(), folder.0.join("cover.jpg"), folder.0.join("gone")]);
        let names: Vec<_> = found
            .flacs
            .iter()
            .map(|path| path.strip_prefix(&folder.0).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(names, ["loose.flac", "A/z.flac", "A/disc 1/x.flac", "b/1.FLAC", "b/2.flac"]);
        assert_eq!((found.ignored, found.unreadable), (2, 0));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_back_to_the_folder_does_not_loop() {
        let folder = TestFolder::new("links");
        folder.add("a/song.flac", b"");
        std::os::unix::fs::symlink(&folder.0, folder.0.join("a/loop")).unwrap();
        assert_eq!(find(vec![folder.0.clone()]).flacs.len(), 1);
    }
}
