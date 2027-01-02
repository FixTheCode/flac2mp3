/// copies the names, the other tags and the pictures of a FLAC or APE to an MP3 tag.
use crate::convert::Result;
use crate::cue::{Album, Track};

use id3::frame::{Comment, ExtendedText, Lyrics, Picture, PictureType};
use ape_decoder::{ApeTag, TagFieldType};
use id3::{Tag, TagLike};

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

// FLAC names that have a place of their own in an MP3. where two names share a place, the first wins
const TEXTS: [(&str, &str); 22] = [
    ("TITLE", "TIT2"),
    ("SUBTITLE", "TIT3"),
    ("ARTIST", "TPE1"),
    ("ALBUM", "TALB"),
    ("ALBUMARTIST", "TPE2"),
    ("ALBUM ARTIST", "TPE2"),
    ("CONDUCTOR", "TPE3"),
    ("REMIXER", "TPE4"),
    ("COMPOSER", "TCOM"),
    ("LYRICIST", "TEXT"),
    ("GENRE", "TCON"),
    ("GROUPING", "TIT1"),
    ("BPM", "TBPM"),
    ("INITIALKEY", "TKEY"),
    ("KEY", "TKEY"),
    ("LANGUAGE", "TLAN"),
    ("ISRC", "TSRC"),
    ("COPYRIGHT", "TCOP"),
    ("LABEL", "TPUB"),
    ("PUBLISHER", "TPUB"),
    ("ORGANIZATION", "TPUB"),
    ("COMPILATION", "TCMP"),
];

// these describe the file, not the music
const FILE_ONLY: [&str; 4] =
    ["ENCODER", "ENCODER SETTINGS", "ENCODING", "WAVEFORMATEXTENSIBLE_CHANNEL_MASK"];

// the texts, by their name in capitals. APE names are changed to the FLAC ones
type Values = BTreeMap<String, Vec<String>>;

#[derive(Default)]
pub struct Tags {
    values: Values,
    pictures: Vec<Picture>,
}

impl Tags {
    pub fn read(path: &Path) -> Result<Self> {
        if path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("ape")) {
            return Self::read_ape(path);
        }
        Ok(Self::from_flac(&metaflac::Tag::read_from_path(path)?))
    }

    fn from_flac(flac: &metaflac::Tag) -> Self {
        let mut tags = Self::default();
        for (name, texts) in flac.vorbis_comments().iter().flat_map(|found| &found.comments) {
            tags.add(name, texts.iter().map(String::as_str));
        }
        tags.pictures = flac
            .pictures()
            .map(|picture| Picture {
                mime_type: picture.mime_type.clone(),
                picture_type: picture_type(picture.picture_type as u8),
                description: picture.description.clone(),
                data: picture.data.clone(),
            })
            .collect();
        tags
    }

    fn read_ape(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let tag = ape_decoder::read_tag(&mut file)
            .map_err(|error| format!("its tags can't be read ({error})"))?;
        if let Some(tag) = tag.filter(|tag| !tag.fields.is_empty()) {
            return Ok(Self::from_ape(&tag));
        }

        // old programs put an MP3 tag in APE files instead
        let mut tags = Self::default();
        if let Ok(tag) = id3::v1::Tag::read_from_path(path) {
            let track = tag.track.map(|track| track.to_string()).unwrap_or_default();
            for (name, text) in [
                ("TITLE", tag.title.as_str()),
                ("ARTIST", &tag.artist),
                ("ALBUM", &tag.album),
                ("DATE", &tag.year),
                ("COMMENT", &tag.comment),
                ("GENRE", tag.genre().unwrap_or_default()),
                ("TRACKNUMBER", &track),
            ] {
                tags.add(name, [text].into_iter());
            }
        }
        Ok(tags)
    }

    fn from_ape(ape: &ApeTag) -> Self {
        let mut tags = Self::default();
        for field in &ape.fields {
            let name = field.name.to_uppercase();
            match field.field_type() {
                TagFieldType::TextUtf8 => {
                    let name = match name.as_str() {
                        "YEAR" => "DATE",
                        "TRACK" => "TRACKNUMBER",
                        "DISC" => "DISCNUMBER",
                        name => name,
                    };
                    // several values are separated by a zero
                    tags.add(name, String::from_utf8_lossy(&field.value).split('\0'));
                }
                TagFieldType::Binary if name.starts_with("COVER ART") => {
                    tags.pictures.extend(ape_picture(&name, &field.value));
                }
                _ => {}
            }
        }
        tags
    }

    fn add<'a>(&mut self, name: &str, texts: impl Iterator<Item = &'a str>) {
        // the case of the names doesn't matter
        let name = name.to_uppercase();
        let texts: Vec<_> =
            texts.map(str::trim).filter(|text| !text.is_empty()).map(str::to_string).collect();
        if !texts.is_empty() && !FILE_ONLY.contains(&name.as_str()) {
            self.values.entry(name).or_default().extend(texts);
        }
    }

    /// The result is for version 2.3, because older players don't know 2.4.
    pub fn to_id3(&self) -> Tag {
        make(self.values.clone(), &self.pictures)
    }

    /// For one track of a file that holds a whole album.
    ///
    /// The tags of the file say more about the album, because people correct those. Only the cue
    /// sheet knows the tracks.
    pub fn track_to_id3(&self, album: &Album, track: &Track) -> Tag {
        let mut values = self.values.clone();
        values.retain(|name, _| !is_about_one_track(name));

        let album_artist = ["ALBUMARTIST", "ALBUM ARTIST", "ARTIST"]
            .iter()
            .find_map(|name| values.get(*name))
            .map_or_else(|| album.artist.clone(), |texts| texts.join("; "));
        let artist = if track.artist.is_empty() { &album_artist } else { &track.artist };

        let mut set = |name: &str, text: &str, replace: bool| {
            if !text.is_empty() && (replace || !values.contains_key(name)) {
                values.insert(name.to_string(), vec![text.to_string()]);
            }
        };
        set("TITLE", &track.name(), true);
        set("ARTIST", artist, true);
        set("COMPOSER", &track.composer, true);
        set("ISRC", &track.isrc, true);
        set("TRACKNUMBER", &track.number.to_string(), true);
        set("TRACKTOTAL", &album.total.to_string(), true);
        set("ALBUM", &album.title, false);
        set("ALBUMARTIST", &album_artist, false);
        set("DATE", &album.date, false);
        set("GENRE", &album.genre, false);
        set("DISCNUMBER", &album.disc, false);
        set("DISCTOTAL", &album.discs, false);

        make(values, &self.pictures)
    }
}

// the picture follows its file name and a zero
fn ape_picture(name: &str, value: &[u8]) -> Option<Picture> {
    let zero = value.iter().position(|byte| *byte == 0)?;
    let data = value[zero + 1..].to_vec();
    let mime_type = match data.as_slice() {
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [b'G', b'I', b'F', ..] => "image/gif",
        [b'B', b'M', ..] => "image/bmp",
        _ => return None,
    };
    let picture_type = match name {
        "COVER ART (FRONT)" => PictureType::CoverFront,
        "COVER ART (BACK)" => PictureType::CoverBack,
        _ => PictureType::Other,
    };
    Some(Picture {
        mime_type: mime_type.to_string(),
        picture_type,
        description: String::new(),
        data,
    })
}

// true for tags that would be wrong on most tracks, if the file of an album has them
fn is_about_one_track(name: &str) -> bool {
    [
        "TITLE",
        "SUBTITLE",
        "TRACKNUMBER",
        "TRACKTOTAL",
        "TOTALTRACKS",
        "ISRC",
        "BPM",
        "KEY",
        "INITIALKEY",
        "LYRICS",
        "UNSYNCEDLYRICS",
        "CUESHEET",
        "LOG",
        "MUSICBRAINZ_TRACKID",
        "MUSICBRAINZ_RELEASETRACKID",
        "ACOUSTID_ID",
        "ACOUSTID_FINGERPRINT",
    ]
    .contains(&name)
        // foobar2000 stores the tags of each track under names like CUE_TRACK01_TITLE
        || name.starts_with("CUE_TRACK")
        || name.starts_with("REPLAYGAIN_TRACK")
}

fn make(mut values: Values, pictures: &[Picture]) -> Tag {
    // version 2.3 has no standard way to store several values, such as two artists
    let mut take = |name: &str| values.remove(name).map(|texts| texts.join("; "));
    let mut tag = Tag::new();

    for (name, id) in TEXTS {
        if let Some(text) = take(name)
            && tag.get(id).is_none()
        {
            tag.set_text(id, text);
        }
    }

    for (id, number, totals) in [
        ("TRCK", "TRACKNUMBER", ["TRACKTOTAL", "TOTALTRACKS"]),
        ("TPOS", "DISCNUMBER", ["DISCTOTAL", "TOTALDISCS"]),
    ] {
        let [first, second] = totals.map(&mut take);
        match (take(number), first.or(second)) {
            (Some(number), Some(total)) if !number.contains('/') => {
                tag.set_text(id, format!("{number}/{total}"));
            }
            (Some(number), _) => tag.set_text(id, number),
            (None, _) => {}
        }
    }

    // such as 1998 or 1998-05-31. version 2.3 stores the day and month apart from the year
    let (date, year) = (take("DATE"), take("YEAR"));
    if let Some(date) = date.or(year) {
        let digits = |range: std::ops::Range<usize>| date.get(range).filter(|part: &&str| part.bytes().all(|b| b.is_ascii_digit()));
        if let Some(year) = digits(0..4) {
            tag.set_text("TYER", year);
            if let (Some(month), Some(day), 10) = (digits(5..7), digits(8..10), date.len()) {
                tag.set_text("TDAT", format!("{day}{month}"));
            }
        }
    }

    let (comment, description) = (take("COMMENT"), take("DESCRIPTION"));
    if let Some(text) = comment.or(description) {
        tag.add_frame(Comment { lang: "eng".to_string(), description: String::new(), text });
    }
    let (lyrics, unsynced) = (take("LYRICS"), take("UNSYNCEDLYRICS"));
    if let Some(text) = lyrics.or(unsynced) {
        tag.add_frame(Lyrics { lang: "eng".to_string(), description: String::new(), text });
    }

    // everything else keeps its name, such as the volume levels and the MusicBrainz ids
    for (description, texts) in values {
        tag.add_frame(ExtendedText { description, value: texts.join("; ") });
    }

    for picture in pictures {
        tag.add_frame(picture.clone());
    }

    tag
}

// FLAC took its numbers from the MP3 standard
fn picture_type(number: u8) -> PictureType {
    use PictureType::*;
    let all = [
        Other, Icon, OtherIcon, CoverFront, CoverBack, Leaflet, Media, LeadArtist, Artist, Conductor,
        Band, Composer, Lyricist, RecordingLocation, DuringRecording, DuringPerformance,
        ScreenCapture, BrightFish, Illustration, BandLogo, PublisherLogo,
    ];
    all.get(usize::from(number)).copied().unwrap_or(Other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::{self, tests::TestFolder};

    fn from_flac(comments: &[(&str, &[&str])]) -> Tag {
        let mut flac = metaflac::Tag::new();
        for (name, values) in comments {
            flac.set_vorbis(*name, values.to_vec());
        }
        Tags::from_flac(&flac).to_id3()
    }

    fn text(tag: &Tag, id: &str) -> Option<String> {
        tag.get(id).and_then(|frame| frame.content().text()).map(str::to_string)
    }

    #[test]
    fn every_name_finds_its_place() {
        let tag = from_flac(&[
            ("title", &["Björk 日本"]),
            ("ARTIST", &["One", "Two"]),
            ("LABEL", &["Label"]),
            ("PUBLISHER", &["Other"]),
            ("TRACKNUMBER", &["3"]),
            ("TOTALTRACKS", &["10"]),
            ("DISCNUMBER", &["1/2"]),
            ("DISCTOTAL", &["2"]),
            ("DATE", &["1998-05-31"]),
            ("COMMENT", &["Hello"]),
            ("LYRICS", &["La la"]),
            ("REPLAYGAIN_TRACK_GAIN", &["-7.1 dB"]),
            ("ENCODER", &["reference libFLAC"]),
            ("ALBUM", &[" "]),
        ]);

        for (id, expected) in [
            ("TIT2", Some("Björk 日本")),
            ("TPE1", Some("One; Two")),
            ("TPUB", Some("Label")),
            ("TRCK", Some("3/10")),
            ("TPOS", Some("1/2")),
            ("TYER", Some("1998")),
            ("TDAT", Some("3105")),
            ("TALB", None),
        ] {
            assert_eq!(text(&tag, id).as_deref(), expected, "{id}");
        }
        assert_eq!(tag.comments().next().unwrap().text, "Hello");
        assert_eq!(tag.lyrics().next().unwrap().text, "La la");
        let others: Vec<_> = tag.extended_texts().map(|text| text.description.as_str()).collect();
        assert_eq!(others, ["REPLAYGAIN_TRACK_GAIN"]);
    }

    #[test]
    fn a_track_gets_its_names_from_the_sheet_and_the_rest_from_the_flac() {
        let track = Track { number: 2, title: "Two".into(), ..Default::default() };
        let album = Album {
            title: "Sheet".into(),
            artist: "Band".into(),
            date: "1998".into(),
            total: 9,
            ..Default::default()
        };
        let mut flac = metaflac::Tag::new();
        flac.set_vorbis("title", vec!["Whole album"]);
        flac.set_vorbis("ALBUM", vec!["Corrected"]);
        flac.set_vorbis("CUESHEET", vec!["long"]);
        flac.set_vorbis("REPLAYGAIN_TRACK_GAIN", vec!["-7 dB"]);
        flac.set_vorbis("REPLAYGAIN_ALBUM_GAIN", vec!["-7 dB"]);

        let tag = Tags::from_flac(&flac).track_to_id3(&album, &track);
        for (id, expected) in [
            ("TIT2", "Two"),
            ("TPE1", "Band"),
            ("TPE2", "Band"),
            ("TALB", "Corrected"),
            ("TYER", "1998"),
            ("TRCK", "2/9"),
        ] {
            assert_eq!(text(&tag, id).as_deref(), Some(expected), "{id}");
        }
        let others: Vec<_> = tag.extended_texts().map(|text| text.description.as_str()).collect();
        assert_eq!(others, ["REPLAYGAIN_ALBUM_GAIN"]);

        let guest = Track { artist: "Guest".into(), ..track };
        let tag = Tags::from_flac(&flac).track_to_id3(&album, &guest);
        assert_eq!(text(&tag, "TPE1").as_deref(), Some("Guest"));
        assert_eq!(text(&tag, "TPE2").as_deref(), Some("Band"));
    }

    #[test]
    fn ape_tags_are_copied() {
        let jpeg = [0xFF, 0xD8, 0xFF, 7, 0, 7];
        let mut ape = ApeTag::new();
        for (name, value) in [
            ("Title", "Björk 日本"),
            ("Artist", "One\0Two"),
            ("Year", "1998"),
            ("Track", "3/10"),
            ("Disc", "1"),
            ("Album Artist", "Band"),
            ("Mood", "Happy"),
        ] {
            ape.set(name, value);
        }
        ape.set_binary("Cover Art (Front)", [b"cover.jpg\0", jpeg.as_slice()].concat());
        ape.set_binary("Cover Art (Back)", b"broken".to_vec());

        let tag = Tags::from_ape(&ape).to_id3();
        for (id, expected) in [
            ("TIT2", "Björk 日本"),
            ("TPE1", "One; Two"),
            ("TYER", "1998"),
            ("TRCK", "3/10"),
            ("TPOS", "1"),
            ("TPE2", "Band"),
        ] {
            assert_eq!(text(&tag, id).as_deref(), Some(expected), "{id}");
        }
        assert_eq!(tag.extended_texts().next().unwrap().value, "Happy");
        let pictures: Vec<_> = tag.pictures().collect();
        assert_eq!(pictures.len(), 1);
        assert_eq!(pictures[0].picture_type, PictureType::CoverFront);
        assert_eq!(pictures[0].data, jpeg);
    }

    #[test]
    fn tags_are_found_at_the_end_of_an_ape() {
        let folder = TestFolder::new("ape-tags");
        let path = convert::tests::ape(&folder, "sine_16m_c2000.ape", "a.ape");
        let plain = std::fs::read(&path).unwrap();
        assert_eq!(Tags::read(&path).unwrap().to_id3().frames().count(), 0);

        let mut old = [0; 128];
        old[..8].copy_from_slice(b"TAGTitle");
        old[33..37].copy_from_slice(b"Band");
        std::fs::write(&path, [plain.as_slice(), &old].concat()).unwrap();
        let tag = Tags::read(&path).unwrap().to_id3();
        assert_eq!((tag.title(), tag.artist()), (Some("Title"), Some("Band")));

        // the newer tag wins
        let mut new = ApeTag::new();
        new.set("Title", "New");
        std::fs::write(&path, [plain.as_slice(), &new.to_bytes(), &old].concat()).unwrap();
        let tag = Tags::read(&path).unwrap().to_id3();
        assert_eq!((tag.title(), tag.artist()), (Some("New"), None));
    }

    #[test]
    fn odd_dates_do_not_stop_a_conversion() {
        for (date, year) in [("1998", Some("1998")), ("c. 98", None), ("日本日本", None), ("98", None)] {
            assert_eq!(text(&from_flac(&[("DATE", &[date])]), "TYER").as_deref(), year, "{date}");
        }
    }
}
