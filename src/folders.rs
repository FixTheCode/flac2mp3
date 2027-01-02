//! Finds the FLAC and APE files in what was dropped or picked, including all the folders inside a folder.

use crate::cue::{self, Album, Sheets};
use crate::sound;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Default)]
pub struct Found {
    pub inputs: Vec<PathBuf>,
    /// For each of them, its tracks if it holds a whole album.
    pub albums: Vec<Option<Arc<Album>>>,
    /// Cue sheets that could not be used, and why.
    pub problems: Vec<String>,
    /// Files that were given by name but aren't FLAC or APE.
    pub ignored: usize,
    /// Folders, or entries in one, that could not be read.
    pub unreadable: usize,
}

pub fn find(paths: Vec<PathBuf>) -> Found {
    let mut found = Found::default();
    let mut sheets = Vec::new();
    for path in paths {
        if path.is_dir() {
            walk(path, &mut found);
        } else if is_sound_name(&path) {
            found.inputs.push(path);
        } else if cue::has_extension(&path, "cue") {
            sheets.push(path);
        } else {
            found.ignored += 1;
        }
    }

    // a sheet stands for the files beside it
    for sheet in sheets {
        let before = found.inputs.len();
        let folder = sheet.parent().unwrap_or(Path::new("")).to_path_buf();
        if let Ok(entries) = fs::read_dir(folder) {
            let inputs = entries.flatten().map(|entry| entry.path()).filter(|path| is_sound_name(path));
            found.inputs.extend(inputs.filter(|input| Sheets::only(&sheet).album(input).is_some()));
        }
        if found.inputs.len() == before {
            let name = sheet.file_name().unwrap_or_default().to_string_lossy();
            found.problems.push(format!("{name}: it doesn't fit a FLAC or APE in its folder"));
        }
    }

    let mut sheets = Sheets::default();
    found.albums = found.inputs.iter().map(|input| sheets.album(input)).collect();
    found.problems.extend(sheets.problems());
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
            } else if is_sound_name(&path) && (kind.is_file() || path.is_file()) {
                files.push(path);
            }
        }

        files.sort_by_cached_key(|path| sort_name(path));
        found.inputs.extend(files);

        // the last one is taken first, so put them in reverse
        subfolders.sort_by_cached_key(|path| std::cmp::Reverse(sort_name(path)));
        waiting.extend(subfolders);
    }
}

pub fn is_sound_name(path: &Path) -> bool {
    sound::EXTENSIONS.iter().any(|extension| cue::has_extension(path, extension))
}

fn sort_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::tests::TestFolder;

    #[test]
    fn finds_files_at_every_depth_in_name_order() {
        let folder = TestFolder::new("folders");
        for name in ["b/2.flac", "b/1.FLAC", "A/disc 1/x.flac", "A/z.flac", "loose.APE"] {
            folder.add(name, b"");
        }
        for name in ["cover.jpg", "song.mp3", "._song.flac", "flac", "ape"] {
            folder.add(name, b"");
        }

        let found = find(vec![folder.0.clone(), folder.0.join("cover.jpg"), folder.0.join("gone")]);
        let names: Vec<_> = found
            .inputs
            .iter()
            .map(|path| path.strip_prefix(&folder.0).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(names, ["loose.APE", "A/z.flac", "A/disc 1/x.flac", "b/1.FLAC", "b/2.flac"]);
        assert_eq!((found.ignored, found.unreadable), (2, 0));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_back_to_the_folder_does_not_loop() {
        let folder = TestFolder::new("links");
        folder.add("a/song.flac", b"");
        std::os::unix::fs::symlink(&folder.0, folder.0.join("a/loop")).unwrap();
        assert_eq!(find(vec![folder.0.clone()]).inputs.len(), 1);
    }
}
