/// reads cue sheets: small text files that say where each track of an album starts, when the whole
/// album is one FLAC.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Cue sheets count time in the sectors of a CD.
pub const SECTORS_PER_SECOND: u64 = 75;

// no real sheet comes near this. a large file that is only named .cue must not fill the memory
const MAX_BYTES: u64 = 1024 * 1024;

// 255 bytes is the most that Windows, macOS and Linux allow for one name. Windows also limits the
// whole path to about 260 characters, so stay well below
const MAX_NAME_CHARS: usize = 80;

/// The tracks that one FLAC holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Album {
    pub title: String,
    pub artist: String,
    pub date: String,
    pub genre: String,
    pub disc: String,
    pub discs: String,
    /// Counts the other FLACs of the same sheet too, such as the other side of an LP.
    pub total: usize,
    pub tracks: Vec<Track>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub number: u32,
    pub title: String,
    /// Empty if it is the artist of the album.
    pub artist: String,
    pub composer: String,
    pub isrc: String,
    /// In sectors. The track lasts until the next one starts.
    pub start: u64,
}

impl Track {
    pub fn name(&self) -> String {
        match self.title.trim() {
            "" => format!("Track {}", self.number),
            title => title.to_string(),
        }
    }

    pub fn file_name(&self) -> String {
        format!("{}.mp3", safe_name(&format!("{:02} - {}", self.number, self.name())))
    }
}

// ------------------------------------------
// Finding the sheet of a FLAC
// ------------------------------------------

/// Remembers the sheets of each folder, because a folder can hold many FLACs.
#[derive(Default)]
pub struct Sheets(HashMap<PathBuf, Folder>);

#[derive(Default)]
struct Folder {
    flacs: usize,
    sheets: Vec<(PathBuf, Result<Sheet, String>)>,
    used: bool,
}

impl Sheets {
    /// Knows no other sheet than this one.
    pub fn only(cue: &Path) -> Self {
        let path = cue.parent().unwrap_or(Path::new(""));
        let mut folder = Folder::read(path);
        folder.sheets.retain(|(path, _)| path == cue);
        Self(HashMap::from([(path.to_path_buf(), folder)]))
    }

    /// Returns None if the FLAC has no sheet, or is one track.
    pub fn album(&mut self, flac: &Path) -> Option<Arc<Album>> {
        let path = flac.parent()?;
        let folder = self.0.entry(path.to_path_buf()).or_insert_with(|| Folder::read(path));

        let mut problem = None;
        for (cue, result) in &mut folder.sheets {
            let Ok(sheet) = result else {
                continue;
            };
            let only = folder.flacs == 1;
            let Some(tracks) = sheet.tracks_of(flac, cue, only) else {
                continue;
            };
            // the usual sheet of an album that already is one file for each track
            if tracks.len() < 2 {
                return None;
            }
            match check(tracks, flac) {
                Ok(()) => {
                    folder.used = true;
                    return Some(Arc::new(Album { tracks: tracks.clone(), ..sheet.album.clone() }));
                }
                Err(error) => problem = Some((cue.clone(), error)),
            }
        }

        if let Some((cue, error)) = problem {
            for (path, result) in &mut folder.sheets {
                if *path == cue {
                    *result = Err(error.clone());
                }
            }
        }
        None
    }

    /// The sheets that look like a whole album but could not be used, and why.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for folder in self.0.values().filter(|folder| !folder.used) {
            for (cue, result) in &folder.sheets {
                let name = cue.file_name().unwrap_or_default().to_string_lossy();
                match result {
                    Err(error) => problems.push(format!("{name}: {error}")),
                    Ok(sheet) if sheet.files.iter().any(|(_, tracks)| tracks.len() > 1) => {
                        problems.push(format!(
                            "{name}: no FLAC has its name, or the name inside it"
                        ));
                    }
                    Ok(_) => {}
                }
            }
        }
        problems.sort();
        problems
    }
}

impl Folder {
    fn read(path: &Path) -> Self {
        let mut folder = Self::default();
        let Ok(entries) = std::fs::read_dir(path) else {
            return folder;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if has_extension(&path, "flac") {
                folder.flacs += 1;
            } else if has_extension(&path, "cue") {
                let sheet = read(&path);
                folder.sheets.push((path, sheet));
            }
        }
        folder.sheets.sort_by(|a, b| a.0.cmp(&b.0));
        folder
    }
}

pub fn has_extension(path: &Path, wanted: &str) -> bool {
    // macOS keeps extra data in files such as "._album.cue" on USB sticks and network drives
    let is_mac_data =
        path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("._"));
    !is_mac_data && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case(wanted))
}

/// A sheet of another album would cut at the wrong places, so make sure that the times fit.
fn check(tracks: &[Track], flac: &Path) -> Result<(), String> {
    if !tracks.is_sorted_by(|a, b| a.start < b.start) {
        return Err("its track times are not in order".to_string());
    }

    let tag = metaflac::Tag::read_from_path(flac).map_err(|error| error.to_string())?;
    let info = tag.get_streaminfo().ok_or("the FLAC doesn't say how long it is")?;
    let last = tracks.last().map_or(0, |track| track.start);
    // 0 means that the FLAC doesn't know its length
    if info.total_samples > 0
        && last * u64::from(info.sample_rate) / SECTORS_PER_SECOND >= info.total_samples
    {
        return Err("its last track starts after the end of the FLAC".to_string());
    }
    Ok(())
}

// ------------------------------------------
// Reading a sheet
// ------------------------------------------

#[derive(Debug, Default)]
struct Sheet {
    // without tracks
    album: Album,
    // the name of each sound file, and what it holds
    files: Vec<(String, Vec<Track>)>,
}

impl Sheet {
    fn tracks_of(&self, flac: &Path, cue: &Path, only_flac: bool) -> Option<&Vec<Track>> {
        let lower = |name: Option<&std::ffi::OsStr>| {
            name.unwrap_or_default().to_string_lossy().to_lowercase()
        };
        let stem = lower(flac.file_stem());

        // the name inside is often that of the WAV that the FLAC was made of
        let named = self.files.iter().find(|(name, _)| {
            // the path can come from any system
            let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
            lower(Path::new(name).file_stem()) == stem
        });
        if let Some((_, tracks)) = named {
            return Some(tracks);
        }

        // the FLAC may have been renamed
        let [(_, tracks)] = self.files.as_slice() else {
            return None;
        };
        let cue_stem = lower(cue.file_stem());
        let same_name = cue_stem == stem || cue_stem == lower(flac.file_name());
        (same_name || only_flac).then_some(tracks)
    }
}

fn read(path: &Path) -> Result<Sheet, String> {
    let size = std::fs::metadata(path).map_err(|error| error.to_string())?.len();
    if size > MAX_BYTES {
        return Err("it is too large to be a cue sheet".to_string());
    }
    parse(&decode(&std::fs::read(path).map_err(|error| error.to_string())?))
}

fn decode(bytes: &[u8]) -> String {
    // this also handles UTF-16, if the file says so at the start
    let (text, _, broken) = encoding_rs::UTF_8.decode(bytes);
    if !broken {
        return text.into_owned();
    }
    // what Windows programs in western Europe and America wrote before UTF-8
    encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned()
}

fn parse(text: &str) -> Result<Sheet, String> {
    let mut sheet = Sheet::default();
    // the track that the lines are about, until its start is known
    let mut track: Option<Track> = None;
    let mut in_track = false;
    // CDs can also hold tracks with files for a computer
    let mut is_audio = false;

    for line in text.lines() {
        let (command, rest) = split_word(line);
        match command.to_uppercase().as_str() {
            "FILE" => {
                // the last word is the type, such as WAVE
                let name = match rest.strip_prefix('"').and_then(|rest| rest.rsplit_once('"')) {
                    Some((name, _)) => name,
                    None => rest.rsplit_once(char::is_whitespace).map_or(rest, |(name, _)| name),
                };
                sheet.files.push((name.trim().to_string(), Vec::new()));
            }
            "TRACK" => {
                let (number, kind) = split_word(rest);
                let number = number.parse().map_err(|_| "it has a track without a number")?;
                in_track = true;
                is_audio = kind.eq_ignore_ascii_case("AUDIO");
                track = is_audio.then(|| Track { number, ..Default::default() });
            }
            "INDEX" => {
                let (number, time) = split_word(rest);
                // 0 is the silence before a track, which stays with the one before it, as on a CD
                if number.parse() != Ok(1) {
                    continue;
                }
                if let Some(mut track) = track.take() {
                    track.start = sectors(time)
                        .ok_or_else(|| format!("the time of track {} is not valid", track.number))?;
                    let (_, tracks) = sheet.files.last_mut().ok_or("it doesn't name a file")?;
                    tracks.push(track);
                }
            }
            "REM" => {
                let (name, value) = split_word(rest);
                let field = match name.to_uppercase().as_str() {
                    _ if in_track => continue,
                    "DATE" => &mut sheet.album.date,
                    "GENRE" => &mut sheet.album.genre,
                    "DISCNUMBER" => &mut sheet.album.disc,
                    "TOTALDISCS" => &mut sheet.album.discs,
                    _ => continue,
                };
                *field = unquote(value);
            }
            command @ ("TITLE" | "PERFORMER" | "SONGWRITER" | "ISRC") if is_audio || !in_track => {
                // some programs write these after the INDEX, when the track is already stored
                let current = match &mut track {
                    Some(track) => Some(track),
                    None => sheet.files.last_mut().and_then(|(_, tracks)| tracks.last_mut()),
                };
                let field = match (command, current) {
                    ("TITLE", Some(track)) if in_track => &mut track.title,
                    ("PERFORMER", Some(track)) if in_track => &mut track.artist,
                    ("SONGWRITER", Some(track)) if in_track => &mut track.composer,
                    ("ISRC", Some(track)) if in_track => &mut track.isrc,
                    ("TITLE", _) if !in_track => &mut sheet.album.title,
                    ("PERFORMER", _) if !in_track => &mut sheet.album.artist,
                    _ => continue,
                };
                *field = unquote(rest);
            }
            _ => {}
        }
    }

    sheet.album.total = sheet.files.iter().map(|(_, tracks)| tracks.len()).sum();
    if sheet.album.total == 0 {
        return Err("it has no tracks".to_string());
    }
    Ok(sheet)
}

fn split_word(line: &str) -> (&str, &str) {
    let line = line.trim();
    let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    (word, rest.trim())
}

// a title can have quotes inside it, so only the outer ones are removed
fn unquote(value: &str) -> String {
    let value = value.trim();
    let inner = value.strip_prefix('"').map(|rest| rest.strip_suffix('"').unwrap_or(rest));
    inner.unwrap_or(value).trim().to_string()
}

// minutes, seconds and sectors, such as 63:25:74
fn sectors(time: &str) -> Option<u64> {
    let mut parts = time.split(':').map(|part| part.trim().parse::<u32>().ok().map(u64::from));
    let (minutes, seconds, sectors) = (parts.next()??, parts.next()??, parts.next()??);
    (parts.next().is_none() && seconds < 60 && sectors < SECTORS_PER_SECOND)
        .then_some((minutes * 60 + seconds) * SECTORS_PER_SECOND + sectors)
}

/// Makes a name that Windows, macOS and Linux all accept. It starts with a number, so it can't be one
/// of the names that Windows keeps for devices.
fn safe_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '|' => '-',
            '"' => '\'',
            '<' | '>' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .take(MAX_NAME_CHARS)
        .collect();
    name.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHEET: &str = r#"REM GENRE "Indie Rock"
REM DATE 1998
PERFORMER "The Example Band"
TITLE "Paper Boats"
FILE "D:\Rips\Paper Boats.wav" WAVE
  TRACK 01 AUDIO
    TITLE "What's "This"?"
    ISRC GBAYE9800001
    INDEX 01 00:00:33
  TRACK 02 AUDIO
    TITLE Harbour Lights
    PERFORMER "A. Singer"
    INDEX 00 02:58:00
    INDEX 01 03:00:10
  TRACK 03 MODE1/2352
    TITLE "Video"
    INDEX 01 71:00:00
"#;

    #[test]
    fn a_sheet_gives_the_names_and_times() {
        let sheet = parse(SHEET).unwrap();
        assert_eq!(sheet.album.title, "Paper Boats");
        assert_eq!(sheet.album.artist, "The Example Band");
        assert_eq!((sheet.album.date.as_str(), sheet.album.genre.as_str()), ("1998", "Indie Rock"));
        assert_eq!(sheet.album.total, 2);

        let tracks = &sheet.files[0].1;
        assert_eq!(tracks[0].start, 33);
        assert_eq!(tracks[0].file_name(), "01 - What's 'This'_.mp3");
        assert_eq!(tracks[0].isrc, "GBAYE9800001");
        assert_eq!(tracks[1].start, 180 * 75 + 10);
        assert_eq!((tracks[1].title.as_str(), tracks[1].artist.as_str()), ("Harbour Lights", "A. Singer"));
    }

    #[test]
    fn sheets_from_any_system_can_be_read() {
        let text = "TITLE \"Björk\"\r\nFILE a.wav WAVE\r\nTRACK 1 AUDIO\r\nINDEX 1 0:0:0\r\n";
        let utf16: Vec<u8> = std::iter::once(0xFEFF)
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        let latin: Vec<u8> = text.chars().map(|c| c as u8).collect();
        let with_mark = [b"\xEF\xBB\xBF", text.as_bytes()].concat();

        for bytes in [text.as_bytes(), &utf16, &latin, &with_mark] {
            let sheet = parse(&decode(bytes)).unwrap();
            assert_eq!(sheet.album.title, "Björk");
            assert_eq!(sheet.files[0].0, "a.wav");
        }
    }

    #[test]
    fn bad_sheets_are_refused() {
        for text in [
            "",
            "FILE \"a.wav\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:61:00",
            "FILE \"a.wav\" WAVE\nTRACK 01 AUDIO\nINDEX 01 soon",
            "TRACK 01 AUDIO\nINDEX 01 00:00:00",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_sheet_belongs_to_the_flac_with_its_name() {
        let sheet = parse(SHEET).unwrap();
        let belongs = |flac: &str, cue: &str, only| {
            sheet.tracks_of(Path::new(flac), Path::new(cue), only).is_some()
        };
        assert!(belongs("paper boats.flac", "x.cue", false));
        assert!(belongs("CD.flac", "cd.cue", false));
        assert!(belongs("CD.flac", "CD.flac.cue", false));
        assert!(belongs("CD.flac", "x.cue", true));
        assert!(!belongs("CD.flac", "x.cue", false));
    }
}
