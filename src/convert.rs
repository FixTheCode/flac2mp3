/// makes an MP3 of one FLAC, in the same folder. the FLAC is only read, never changed.
use crate::tags;

use id3::Version;
use mp3lame_encoder::{
    Bitrate, BuildError, Builder, Encoder, FlushGap, InterleavedPcm, Mode, MonoPcm, Quality,
};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::formats::{FormatReader, TrackType, probe::Hint};
use symphonia::core::io::MediaSourceStream;

use std::error::Error;
use std::fmt;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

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

/// `song.flac` becomes `song.mp3` in the same folder.
pub fn mp3_path(flac: &Path) -> PathBuf {
    flac.with_extension("mp3")
}

/// `progress` gets the finished part, from 0 to 1.
///
/// The MP3 only appears once it is complete. After a failure, an MP3 that was there is unchanged.
pub fn convert(
    flac: &Path,
    kbps: u32,
    replace: bool,
    stop: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Result<()> {
    let target = mp3_path(flac);
    let mut sound = Flac::open(flac)?;
    let tag = tags::to_id3(&metaflac::Tag::read_from_path(flac)?);

    let temp = TempFile::beside(flac)?;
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
        if let Some(total) = sound.total {
            progress(sound.done as f32 / total as f32);
        }
    }
    sound.check()?;
    mp3.finish()?;

    // the user was only asked about the files that were there at the start
    if !replace && target.try_exists()? {
        return Err("an MP3 with this name is already there".into());
    }
    Ok(std::fs::rename(&temp.0, &target)?)
}

// ------------------------------------------
// FLAC
// ------------------------------------------

struct Flac {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    rate: u32,
    channels: usize,
    // samples in each channel. None if the file doesn't say
    total: Option<u64>,
    done: u64,
}

impl Flac {
    fn open(path: &Path) -> Result<Self> {
        let source = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("flac");
        let reader = symphonia::default::get_probe()
            .probe(&hint, source, Default::default(), Default::default())
            .map_err(|error| format!("this is not a FLAC file, or it is damaged ({error})"))?;

        let track = reader.default_track(TrackType::Audio).ok_or("the file has no sound")?;
        let details = track
            .codec_params
            .as_ref()
            .and_then(|details| details.audio())
            .ok_or("the file has no sound")?;
        let rate = details.sample_rate.ok_or("the file doesn't say its sample rate")?;
        let channels = details.channels.as_ref().map_or(0, |channels| channels.count());
        if !(1..=2).contains(&channels) {
            return Err(format!("it has {channels} channels, and an MP3 holds at most two").into());
        }

        // compares the sound with the checksum in the file
        let options = AudioDecoderOptions::default().verify(true);
        let decoder = symphonia::default::get_codecs().make_audio_decoder(details, &options)?;
        let total = track.num_frames;

        Ok(Self { reader, decoder, rate, channels, total, done: 0 })
    }

    /// Gets the next part, with the channels in turn. Returns false at the end.
    fn read(&mut self, samples: &mut Vec<f32>) -> Result<bool> {
        let damaged = |error| format!("the FLAC is damaged ({error})");

        let Some(packet) = self.reader.next_packet().map_err(damaged)? else {
            return Ok(false);
        };
        let sound = self.decoder.decode(&packet).map_err(damaged)?;
        self.done += sound.frames() as u64;
        // 32-bit floats hold every detail of 24-bit sound
        sound.copy_to_vec_interleaved(samples);
        Ok(true)
    }

    /// Without this, a damaged FLAC would become an MP3 with a gap that no one is told about.
    fn check(&mut self) -> Result<()> {
        if self.done == 0 {
            return Err("the file has no sound".into());
        }
        if self.total.is_some_and(|total| total != self.done) {
            return Err("the FLAC is damaged (part of the sound is missing)".into());
        }
        // None if the file has no checksum
        if self.decoder.finalize().verify_ok == Some(false) {
            return Err("the FLAC is damaged (the sound doesn't match its checksum)".into());
        }
        Ok(())
    }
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

    fn run(flac: &Path, kbps: u32) -> Result<()> {
        convert(flac, kbps, false, &AtomicBool::new(false), |_| {})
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

    fn samples(path: &Path) -> Vec<f32> {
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
        let error = convert(&folder.0.join("good.flac"), 320, false, &stop, |_| {}).unwrap_err();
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

        convert(&flac, 320, true, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(samples(&mp3).len(), 2 * 44_100);
    }
}
