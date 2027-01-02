/// makes an MP3 of one FLAC or APE, or of one track in it, in the same folder. the original is only
/// read, never changed.
use crate::cue::{Album, SECTORS_PER_SECOND};
use crate::sound::Sound;
use crate::tags::Tags;

use id3::Version;
use mp3lame_encoder::{
    Bitrate, BuildError, Builder, Encoder, FlushGap, InterleavedPcm, Mode, MonoPcm, Quality,
};

use std::error::Error;
use std::fmt;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// The choices in the window, in kbps. 320 is the most that an MP3 can have.
pub const BITRATES: [u32; 6] = [320, 256, 224, 192, 160, 128];
pub const BEST_BITRATE: u32 = BITRATES[0];

// room for what LAME still holds at the end. its documentation asks for 7200
const FLUSH_BYTES: usize = 16 * 1024;

/// The user pressed Stop.
#[derive(Debug)]
pub struct Stopped;

impl fmt::Display for Stopped {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Stopped")
    }
}

impl Error for Stopped {}

/// The MP3 to make.
#[derive(Clone, Debug)]
pub struct Source {
    /// The FLAC or APE.
    pub file: PathBuf,
    /// The album and the position in its list, if the MP3 is one track of the file.
    pub track: Option<(Arc<Album>, usize)>,
}

impl Source {
    /// `song.flac` becomes `song.mp3` in the same folder. A track becomes `01 - Title.mp3` there.
    pub fn mp3_path(&self) -> PathBuf {
        match &self.track {
            None => self.file.with_extension("mp3"),
            Some((album, index)) => self.file.with_file_name(album.tracks[*index].file_name()),
        }
    }
}

/// `progress` gets the finished part, from 0 to 1.
///
/// The MP3 only appears once it is complete. After a failure, an MP3 that was there is unchanged.
///
/// For a track, call `check` on the file first.
pub fn convert(
    source: &Source,
    kbps: u32,
    replace: bool,
    stop: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Result<()> {
    let target = source.mp3_path();
    let mut sound = Sound::open(&source.file)?;
    let tags = Tags::read(&source.file)?;
    let tag = match &source.track {
        None => tags.to_id3(),
        Some((album, index)) => {
            let start = |index: usize| {
                let track = album.tracks.get(index)?;
                Some(track.start * u64::from(sound.rate) / SECTORS_PER_SECOND)
            };
            let (from, to) = (start(*index).unwrap_or(0), start(index + 1));
            sound.select(from, to)?;
            tags.track_to_id3(album, &album.tracks[*index])
        }
    };

    let temp = TempFile::beside(&source.file)?;
    let mut file = BufWriter::new(File::create_new(&temp.0)?);
    if tag.frames().next().is_some() {
        tag.write_to(&mut file, Version::Id3v23)?;
    }
    let mut mp3 = Mp3::start(file, sound.rate, sound.channels, kbps)?;

    let mut samples = Vec::new();
    while sound.read(&mut samples)? {
        if stop.load(Ordering::Relaxed) {
            return Err(Stopped.into());
        }
        mp3.write(&samples)?;
        progress(sound.part());
    }
    sound.check()?;
    mp3.finish()?;

    // the user was only asked about the files that were there at the start
    if !replace && target.try_exists()? {
        return Err("an MP3 with this name is already there".into());
    }
    Ok(std::fs::rename(&temp.0, &target)?)
}

/// Looks for damage anywhere in a file. Its checksum is for all of the sound, so one track can't be
/// checked by itself.
pub fn check(file: &Path, stop: &AtomicBool) -> Result<()> {
    let mut sound = Sound::open(file)?;
    if sound.check_quickly()? {
        return Ok(());
    }
    let mut samples = Vec::new();
    while sound.read(&mut samples)? {
        if stop.load(Ordering::Relaxed) {
            return Err(Stopped.into());
        }
    }
    sound.check()
}

// ------------------------------------------
// MP3
// ------------------------------------------

struct Mp3 {
    file: BufWriter<File>,
    encoder: Encoder,
    channels: usize,
    // where the sound starts, after the tags
    start: u64,
}

impl Mp3 {
    fn start(mut file: BufWriter<File>, rate: u32, channels: usize, kbps: u32) -> Result<Self> {
        let start = file.stream_position()?;
        let encoder = Builder::new().ok_or("could not start the MP3 encoder")?;
        let encoder = set_up(encoder, rate, channels, bitrate(kbps)?)
            .map_err(|error| format!("could not start the MP3 encoder ({error})"))?;
        Ok(Self { file, encoder, channels, start })
    }

    fn write(&mut self, samples: &[f32]) -> Result<()> {
        // LAME's own formula: 1.25 bytes for each sample after a change of rate, plus 7200. the rate
        // at most becomes six times as high, from 8000 to 48000
        let mut mp3 = Vec::with_capacity(samples.len() / self.channels * 8 + 7200);
        if self.channels == 1 {
            self.encoder.encode_to_vec(MonoPcm(samples), &mut mp3)
        } else {
            self.encoder.encode_to_vec(InterleavedPcm(samples), &mut mp3)
        }
        .map_err(|error| error.to_string())?;
        Ok(self.file.write_all(&mp3)?)
    }

    fn finish(mut self) -> Result<()> {
        // FlushNoGap would lose the last 0.03 seconds. it is for one encoder that makes many tracks
        let mut mp3 = Vec::with_capacity(FLUSH_BYTES);
        self.encoder.flush_to_vec::<FlushGap>(&mut mp3).map_err(|error| error.to_string())?;
        self.file.write_all(&mp3)?;

        // LAME left an empty frame at the start for the exact length, which is only known now
        let mut length = Vec::with_capacity(self.encoder.lame_tag_size());
        if self.encoder.lame_tag_encode_to_vec(&mut length).is_some() {
            self.file.seek(SeekFrom::Start(self.start))?;
            self.file.write_all(&length)?;
        }

        Ok(self.file.into_inner()?.sync_all()?)
    }
}

fn set_up(
    encoder: Builder,
    rate: u32,
    channels: usize,
    bitrate: Bitrate,
) -> std::result::Result<Encoder, BuildError> {
    encoder
        .with_num_channels(channels as u8)?
        .with_sample_rate(rate)?
        .with_output_sample_rate(NonZeroU32::new(mp3_rate(rate)))?
        .with_brate(bitrate)?
        .with_mode(if channels == 1 { Mode::Mono } else { Mode::JointStereo })?
        // the slowest and most careful one. NearBest takes less than half the time
        .with_quality(Quality::Best)?
        // tells players the exact length
        .with_to_write_vbr_tag(true)?
        .build()
}

fn bitrate(kbps: u32) -> Result<Bitrate> {
    Ok(match kbps {
        320 => Bitrate::Kbps320,
        256 => Bitrate::Kbps256,
        224 => Bitrate::Kbps224,
        192 => Bitrate::Kbps192,
        160 => Bitrate::Kbps160,
        128 => Bitrate::Kbps128,
        _ => return Err(format!("{kbps} kbps is not one of the choices").into()),
    })
}

/// An MP3 has at most 48000 samples a second, and below 32000 it can't have 320 kbps.
fn mp3_rate(rate: u32) -> u32 {
    match rate {
        32_000 | 44_100 | 48_000 => rate,
        // such as 88200, 176400 and 22050. a simple ratio keeps the most detail
        _ if rate.is_multiple_of(11_025) => 44_100,
        _ => 48_000,
    }
}

// ------------------------------------------
// Unfinished files
// ------------------------------------------

/// An unfinished file in the folder of the finished one. It is removed if it isn't renamed.
struct TempFile(PathBuf);

impl TempFile {
    fn beside(path: &Path) -> Result<Self> {
        // several files are made at the same time
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);

        let folder = path.parent().ok_or("the file has no folder")?;
        Ok(Self(folder.join(format!(".flac-to-mp3-{}-{number}.tmp", std::process::id()))))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        // fails after the rename, because the file is gone
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use id3::TagLike;
    use std::process::Command;

    /// A folder of its own for each test, removed when the test ends.
    pub struct TestFolder(pub PathBuf);

    impl TestFolder {
        pub fn new(name: &str) -> Self {
            let name = format!("flac-to-mp3-{}-{name}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        pub fn add(&self, name: &str, content: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            path
        }

        /// Makes a FLAC of a tone with ffmpeg. `options` change it.
        pub fn tone(&self, name: &str, seconds: f32, options: &[&str]) -> PathBuf {
            let path = self.0.join(name);
            let tone = format!("sine=frequency=1000:sample_rate=44100:duration={seconds}");
            let done = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", &tone, "-ac", "2"])
                .args(options)
                .arg(&path)
                .status()
                .expect("these tests need ffmpeg");
            assert!(done.success());
            path
        }

        pub fn files(&self) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TestFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn whole(flac: &Path) -> Source {
        Source { file: flac.to_path_buf(), track: None }
    }

    fn mp3_path(flac: &Path) -> PathBuf {
        whole(flac).mp3_path()
    }

    fn run(flac: &Path, kbps: u32) -> Result<()> {
        convert(&whole(flac), kbps, false, &AtomicBool::new(false), |_| {})
    }

    // sample rate, channels and bitrate
    fn probe(path: &Path) -> String {
        let output = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "a", "-of", "csv=p=0"])
            .args(["-show_entries", "stream=codec_name,sample_rate,channels,bit_rate"])
            .arg(path)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    pub fn samples(path: &Path) -> Vec<f32> {
        let output = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(["-map", "0:a", "-f", "f32le", "-"])
            .output()
            .unwrap();
        assert!(output.stderr.is_empty(), "{}", String::from_utf8_lossy(&output.stderr));
        output.stdout.as_chunks().0.iter().map(|bytes| f32::from_le_bytes(*bytes)).collect()
    }

    // how loud the difference is compared with the sound, in dB
    fn difference(flac: &Path) -> f64 {
        let (before, after) = (samples(flac), samples(&mp3_path(flac)));
        assert_eq!(before.len(), after.len());
        let power = |values: &mut dyn Iterator<Item = f32>| values.map(|v| f64::from(v * v)).sum::<f64>();
        let noise = power(&mut before.iter().zip(&after).map(|(a, b)| a - b));
        10.0 * (noise / power(&mut before.iter().copied())).log10()
    }

    #[test]
    fn every_bitrate_gives_that_bitrate_and_the_same_sound() {
        let folder = TestFolder::new("bitrates");
        for kbps in BITRATES {
            let flac = folder.tone(&format!("{kbps}.v1.flac"), 3.0, &[]);
            let before = std::fs::read(&flac).unwrap();
            run(&flac, kbps).unwrap();

            let mp3 = folder.0.join(format!("{kbps}.v1.mp3"));
            assert_eq!(probe(&mp3), format!("mp3,44100,2,{kbps}000"));
            // a shift of one sample would already give -17
            assert!(difference(&flac) < -20.0, "{kbps}: {}", difference(&flac));
            assert_eq!(std::fs::read(&flac).unwrap(), before);
        }
        assert_eq!(folder.files().len(), 2 * BITRATES.len());
    }

    #[test]
    fn unusual_sound_becomes_a_320_kbps_mp3() {
        let folder = TestFolder::new("unusual");
        for (rate, channels, depth, expected) in [
            ("44100", "1", "s16", 44_100),
            ("48000", "2", "s32", 48_000),
            ("96000", "2", "s32", 48_000),
            ("176400", "2", "s32", 44_100),
            ("192000", "1", "s32", 48_000),
            ("22050", "2", "s16", 44_100),
            ("8000", "1", "s16", 48_000),
        ] {
            let flac = folder.tone(
                &format!("{rate}-{channels}.flac"),
                2.0,
                &["-ar", rate, "-ac", channels, "-sample_fmt", depth],
            );
            run(&flac, 320).unwrap();
            assert_eq!(probe(&mp3_path(&flac)), format!("mp3,{expected},{channels},320000"));

            let length = samples(&mp3_path(&flac)).len() as f64
                / f64::from(expected)
                / channels.parse::<f64>().unwrap();
            assert!((length - 2.0).abs() < 0.002, "{rate}: {length} seconds");
        }
    }

    #[test]
    fn tags_and_art_are_copied() {
        let folder = TestFolder::new("tags");
        let flac = folder.tone("a.flac", 1.0, &[]);
        let art = folder.0.join("art.jpg");
        let image = ["-v", "error", "-f", "lavfi", "-i", "testsrc=size=800x800", "-frames:v", "1"];
        assert!(Command::new("ffmpeg").args(image).arg(&art).status().unwrap().success());
        let art = std::fs::read(art).unwrap();

        let mut tag = metaflac::Tag::read_from_path(&flac).unwrap();
        tag.set_vorbis("TITLE", vec!["Björk 日本"]);
        tag.set_vorbis("TRACKNUMBER", vec!["3"]);
        tag.add_picture("image/jpeg", metaflac::block::PictureType::CoverFront, art.clone());
        tag.save().unwrap();

        // some old programs put an MP3 tag before the FLAC
        let mut with_id3 = Vec::new();
        id3::Tag::new().write_to(&mut with_id3, Version::Id3v23).unwrap();
        with_id3.extend(std::fs::read(&flac).unwrap());
        let odd = folder.add("odd.flac", &with_id3);

        for flac in [flac, odd] {
            run(&flac, 320).unwrap();
            let tag = id3::Tag::read_from_path(mp3_path(&flac)).unwrap();
            assert_eq!(tag.version(), Version::Id3v23);
            assert_eq!(tag.title(), Some("Björk 日本"));
            assert_eq!(tag.track(), Some(3));
            let picture = tag.pictures().next().unwrap();
            assert_eq!(picture.picture_type, id3::frame::PictureType::CoverFront);
            assert_eq!(picture.data, art);
            assert_eq!(samples(&mp3_path(&flac)).len(), 2 * 44_100);
        }
    }

    #[test]
    fn tracks_are_cut_at_the_exact_sample() {
        let folder = TestFolder::new("cuts");
        // noise, because a cut in the wrong place of a tone can look right
        let noise = "anoisesrc=color=pink:duration=20:sample_rate=96000:amplitude=0.4:seed=1";
        for (rate, depth, block) in
            [("44100", "s16", "4096"), ("44100", "s16", "1152"), ("96000", "s32", "4608"), ("48000", "s16", "4096")]
        {
            let flac = folder.0.join(format!("{rate}-{block}.flac"));
            let made = Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i", noise, "-ac", "2", "-ar", rate])
                .args(["-sample_fmt", depth, "-frame_size", block])
                .arg(&flac)
                .status();
            assert!(made.unwrap().success());

            let before = samples(&flac);
            let starts = [33, 34, 517, 801, 1499];
            let mut joined = Vec::new();
            for index in 0..starts.len() {
                let mut sound = Sound::open(&flac).unwrap();
                let rate = u64::from(sound.rate);
                let end = starts.get(index + 1).map(|start| start * rate / 75);
                sound.select(starts[index] * rate / 75, end).unwrap();
                let mut part = Vec::new();
                while sound.read(&mut part).unwrap() {
                    joined.extend_from_slice(&part);
                }
                sound.check().unwrap();
            }
            let first = 33 * rate.parse::<usize>().unwrap() / 75 * 2;
            assert!(joined == before[first..], "{rate} {block}");
        }
    }

    /// Copies one of the sounds that the official program made.
    pub fn ape(folder: &TestFolder, sample: &str, name: &str) -> PathBuf {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ape").join(sample);
        folder.add(name, &std::fs::read(from).unwrap())
    }

    #[test]
    fn apes_become_mp3s_with_the_same_sound() {
        let folder = TestFolder::new("apes");
        for (sample, channels) in [
            ("multiframe_16s_c2000.ape", 2),
            ("sine_24s_c2000.ape", 2),
            ("sine_16m_c2000.ape", 1),
            ("sine_8s_c2000.ape", 2),
            ("sine_16s_c5000.ape", 2),
        ] {
            let ape = ape(&folder, sample, sample);
            // ffmpeg has a decoder of its own, so this also checks ours
            let mut ours = Vec::new();
            let mut part = Vec::new();
            let mut sound = Sound::open(&ape).unwrap();
            while sound.read(&mut part).unwrap() {
                ours.extend_from_slice(&part);
            }
            sound.check().unwrap();
            assert!(ours == samples(&ape), "{sample}");

            run(&ape, 320).unwrap();
            assert_eq!(probe(&mp3_path(&ape)), format!("mp3,44100,{channels},320000"));
            assert!(difference(&ape) < -20.0, "{sample}: {}", difference(&ape));
        }
    }

    #[test]
    fn apes_are_cut_at_the_exact_sample() {
        let folder = TestFolder::new("ape-cuts");
        // it has two blocks, and the second starts at 73728
        let ape = ape(&folder, "multiframe_16s_c2000.ape", "a.ape");
        let all = samples(&ape);
        for (from, to) in
            [(0, Some(588)), (588, Some(73_728)), (73_728, Some(73_729)), (70_000, Some(80_000)), (100_000, None)]
        {
            let mut sound = Sound::open(&ape).unwrap();
            sound.select(from, to).unwrap();
            let (mut cut, mut part) = (Vec::new(), Vec::new());
            while sound.read(&mut part).unwrap() {
                cut.extend_from_slice(&part);
            }
            sound.check().unwrap();
            let to = to.map_or(all.len(), |to| to as usize * 2);
            assert!(cut == all[from as usize * 2..to], "{from}");
        }
    }

    #[test]
    fn a_damaged_ape_is_refused() {
        let folder = TestFolder::new("ape-damage");
        let good = std::fs::read(ape(&folder, "multiframe_16s_c2000.ape", "a.ape")).unwrap();
        check(&folder.0.join("a.ape"), &AtomicBool::new(false)).unwrap();

        let mut changed = good.clone();
        changed[100_000] ^= 0x55;
        folder.add("changed.ape", &changed);
        folder.add("cut.ape", &good[..good.len() / 2]);
        folder.add("text.ape", b"this is not music");
        folder.add("empty.ape", b"");
        let mut old = good;
        old[4..6].copy_from_slice(&3920u16.to_le_bytes());
        folder.add("old.ape", &old);

        let before = folder.files();
        for (name, reason) in [
            ("changed", "damaged"),
            ("cut", "damaged"),
            ("text", "not an APE"),
            ("empty", "not an APE"),
            ("old", "too old"),
        ] {
            let path = folder.0.join(name).with_extension("ape");
            let error = run(&path, 320).unwrap_err();
            assert!(error.to_string().contains(reason), "{name}: {error}");
            assert!(check(&path, &AtomicBool::new(false)).is_err(), "{name}");
        }
        assert_eq!(folder.files(), before);
    }

    #[test]
    fn a_failure_leaves_no_file_behind() {
        let folder = TestFolder::new("failures");
        let good = std::fs::read(folder.tone("good.flac", 3.0, &[])).unwrap();
        folder.tone("surround.flac", 1.0, &["-ac", "6"]);
        folder.add("cut.flac", &good[..good.len() / 2]);
        let mut changed = good.clone();
        let middle = changed.len() / 2;
        for byte in &mut changed[middle..middle + 50] {
            *byte ^= 0x55;
        }
        folder.add("changed.flac", &changed);
        folder.add("text.flac", b"this is not music");
        folder.add("empty.flac", b"");
        let before = folder.files();

        for (name, reason) in [
            ("cut", "damaged"),
            ("changed", "damaged"),
            ("text", "not a FLAC"),
            ("empty", "not a FLAC"),
            ("surround", "6 channels"),
        ] {
            let error = run(&folder.0.join(name).with_extension("flac"), 320).unwrap_err();
            assert!(error.to_string().contains(reason), "{name}: {error}");
        }
        let stop = AtomicBool::new(true);
        let error = convert(&whole(&folder.0.join("good.flac")), 320, false, &stop, |_| {}).unwrap_err();
        assert!(error.is::<Stopped>());
        assert_eq!(folder.files(), before);
    }

    #[test]
    fn an_mp3_is_only_replaced_if_that_was_asked() {
        let folder = TestFolder::new("replace");
        let flac = folder.tone("a.flac", 1.0, &[]);
        let mp3 = folder.add("a.mp3", b"mine");

        assert!(run(&flac, 320).is_err());
        assert_eq!(std::fs::read(&mp3).unwrap(), b"mine");
        assert_eq!(folder.files(), ["a.flac", "a.mp3"]);

        convert(&whole(&flac), 320, true, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(samples(&mp3).len(), 2 * 44_100);
    }
}
