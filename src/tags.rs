/// copies the names, the other tags and the pictures of a FLAC to an MP3 tag.
use id3::frame::{Comment, ExtendedText, Lyrics, Picture, PictureType};
use id3::{Tag, TagLike};

use std::collections::BTreeMap;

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

// these describe the FLAC file, not the music
const FLAC_ONLY: [&str; 4] =
    ["ENCODER", "ENCODER SETTINGS", "ENCODING", "WAVEFORMATEXTENSIBLE_CHANNEL_MASK"];

/// The result is for version 2.3, because older players don't know 2.4.
pub fn to_id3(flac: &metaflac::Tag) -> Tag {
    // the case of the names doesn't matter in a FLAC
    let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(comments) = flac.vorbis_comments() {
        for (name, texts) in &comments.comments {
            let texts = texts.iter().map(|text| text.trim()).filter(|text| !text.is_empty());
            values.entry(name.to_uppercase()).or_default().extend(texts.map(str::to_string));
        }
    }
    values.retain(|name, texts| !texts.is_empty() && !FLAC_ONLY.contains(&name.as_str()));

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

    for picture in flac.pictures() {
        tag.add_frame(Picture {
            mime_type: picture.mime_type.clone(),
            picture_type: picture_type(picture.picture_type as u8),
            description: picture.description.clone(),
            data: picture.data.clone(),
        });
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

    fn convert(comments: &[(&str, &[&str])]) -> Tag {
        let mut flac = metaflac::Tag::new();
        for (name, values) in comments {
            flac.set_vorbis(*name, values.to_vec());
        }
        to_id3(&flac)
    }

    fn text(tag: &Tag, id: &str) -> Option<String> {
        tag.get(id).and_then(|frame| frame.content().text()).map(str::to_string)
    }

    #[test]
    fn every_name_finds_its_place() {
        let tag = convert(&[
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
    fn odd_dates_do_not_stop_a_conversion() {
        for (date, year) in [("1998", Some("1998")), ("c. 98", None), ("日本日本", None), ("98", None)] {
            assert_eq!(text(&convert(&[("DATE", &[date])]), "TYER").as_deref(), year, "{date}");
        }
    }
}
