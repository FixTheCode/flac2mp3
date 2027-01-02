/// reads the sound of FLAC and APE files. the files are never changed.
use crate::convert::Result;

use ape_decoder::ApeDecoder;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::formats::{FormatReader, SeekMode, SeekTo, TrackType, probe::Hint};
use symphonia::core::io::MediaSourceStream;

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

/// The files that can be converted.
pub const EXTENSIONS: [&str; 2] = ["flac", "ape"];

/// The sound of a file, or a part of it.
pub struct Sound {
    decoder: Box<dyn Decode>,
    pub rate: u32,
    pub channels: usize,
    // these count the samples in each channel. the end is None if the file doesn't say
    start: u64,
    end: Option<u64>,
    position: u64,
    // the checksum of a file can only be compared after reading everything
    whole: bool,
}

trait Decode {
    /// Gets the next samples, with the channels in turn. Returns false at the end.
    fn read(&mut self, samples: &mut Vec<f32>) -> Result<bool>;
    /// Goes to this sample or a little before it. Returns the place.
    fn seek(&mut self, sample: u64) -> Result<u64>;
    /// Compares everything that was read with the checksum of the file.
    fn is_damaged(&mut self) -> bool;
    /// Looks for damage without decoding. Returns false if the file can't be checked like that.
    fn check_quickly(&mut self) -> Result<bool>;
}

// what a decoder finds out about a file
struct Details {
    decoder: Box<dyn Decode>,
    rate: u32,
    channels: usize,
    total: Option<u64>,
}

impl Sound {
    pub fn open(path: &Path) -> Result<Self> {
        let is_ape = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("ape"));
        let Details { decoder, rate, channels, total } =
            if is_ape { Ape::open(path)? } else { Flac::open(path)? };
        if !(1..=2).contains(&channels) {
            return Err(format!("it has {channels} channels, and an MP3 holds at most two").into());
        }
        Ok(Self { decoder, rate, channels, start: 0, end: total, position: 0, whole: true })
    }

    /// The number of samples in each channel, if the file says so.
    pub fn total(&self) -> Option<u64> {
        self.end
    }

    /// Reads only this part. Without `to`, it lasts until the end.
    pub fn select(&mut self, from: u64, to: Option<u64>) -> Result<()> {
        if from > 0 {
            // `read` drops what comes before the start
            self.position = self.decoder.seek(from)?;
            if self.position > from {
                return Err("could not find the start of the track".into());
            }
        }
        self.start = from;
        self.end = to.or(self.end);
        self.whole = false;
        Ok(())
    }

    /// The finished part, from 0 to 1.
    pub fn part(&self) -> f32 {
        let Some(end) = self.end else {
            return 0.0;
        };
        self.position.saturating_sub(self.start) as f32 / (end - self.start).max(1) as f32
    }

    /// Gets the next samples, with the channels in turn. Returns false at the end.
    pub fn read(&mut self, samples: &mut Vec<f32>) -> Result<bool> {
        if !self.whole && self.end == Some(self.position) {
            return Ok(false);
        }
        if !self.decoder.read(samples)? {
            return Ok(false);
        }

        let first = self.position;
        let mut last = first + (samples.len() / self.channels) as u64;
        if !self.whole {
            if let Some(end) = self.end.filter(|end| *end < last) {
                samples.truncate((end - first) as usize * self.channels);
                last = end;
            }
            let before = self.start.saturating_sub(first) as usize * self.channels;
            samples.drain(..before.min(samples.len()));
        }
        self.position = last;
        Ok(true)
    }

    /// Call this after the last `read`. Without it, a damaged file would become an MP3 with a gap
    /// that no one is told about.
    pub fn check(&mut self) -> Result<()> {
        if self.position <= self.start {
            return Err("the file has no sound".into());
        }
        if self.end.is_some_and(|end| end != self.position) {
            return Err("the file is damaged (part of the sound is missing)".into());
        }
        if self.whole && self.decoder.is_damaged() {
            return Err("the file is damaged (the sound doesn't match its checksum)".into());
        }
        Ok(())
    }

    /// Returns false if the only way to check the file is to read all of it.
    pub fn check_quickly(&mut self) -> Result<bool> {
        self.decoder.check_quickly()
    }
}

// ------------------------------------------
// FLAC
// ------------------------------------------

struct Flac {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
}

impl Flac {
    fn open(path: &Path) -> Result<Details> {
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

        // compares the sound with the checksum in the file
        let options = AudioDecoderOptions::default().verify(true);
        let decoder = symphonia::default::get_codecs().make_audio_decoder(details, &options)?;
        let total = track.num_frames;

        Ok(Details { decoder: Box::new(Self { reader, decoder }), rate, channels, total })
    }
}

impl Decode for Flac {
    fn read(&mut self, samples: &mut Vec<f32>) -> Result<bool> {
        let damaged = |error| format!("the file is damaged ({error})");

        let Some(packet) = self.reader.next_packet().map_err(damaged)? else {
            return Ok(false);
        };
        let sound = self.decoder.decode(&packet).map_err(damaged)?;
        // 32-bit floats hold every detail of 24-bit sound
        sound.copy_to_vec_interleaved(samples);
        Ok(true)
    }

    fn seek(&mut self, sample: u64) -> Result<u64> {
        let place = SeekTo::Timestamp { ts: sample.try_into()?, track_id: 0 };
        let found = self
            .reader
            .seek(SeekMode::Accurate, place)
            .map_err(|error| format!("could not find the start of the track ({error})"))?;
        self.decoder.reset();
        Ok(found.actual_ts.get().try_into()?)
    }

    fn is_damaged(&mut self) -> bool {
        // None if the file has no checksum
        self.decoder.finalize().verify_ok == Some(false)
    }

    fn check_quickly(&mut self) -> Result<bool> {
        Ok(false)
    }
}

// ------------------------------------------
// APE
// ------------------------------------------

// an APE is made of large blocks, of up to half a minute. they are passed on in smaller parts, so that
// the progress moves and Stop works soon
const PART_SAMPLES: usize = 32 * 1024;

// 3.95
const OLDEST_VERSION: u16 = 3950;

struct Ape {
    decoder: ApeDecoder<FullReads>,
    next_block: u32,
    // the bytes of the current block, and how many of them were passed on
    block: Vec<u8>,
    used: usize,
}

impl Ape {
    fn open(path: &Path) -> Result<Details> {
        let mut file = File::open(path)?;
        // the decoder doesn't know the layout of very old files, so it would call them damaged
        let mut start = [0; 6];
        if file.read_exact(&mut start).is_ok() && start.starts_with(b"MAC ") {
            let version = u16::from_le_bytes([start[4], start[5]]);
            if version < OLDEST_VERSION {
                return Err(format!(
                    "it is too old. Monkey's Audio {}.{:02} made it, and this app needs 3.95 or later",
                    version / 1000,
                    version % 1000 / 10
                )
                .into());
            }
        }
        file.rewind()?;

        // some damage makes the decoder panic. that must not end the search for files
        let decoder = catch_unwind(AssertUnwindSafe(|| ApeDecoder::new(FullReads(file))))
            .map_err(|_| "this is not an APE file, or it is damaged")?
            .map_err(|error| format!("this is not an APE file, or it is damaged ({error})"))?;
        let info = decoder.info();
        if info.is_floating_point {
            return Err("it has floating-point sound, which this app can't read".into());
        }
        let (rate, channels) = (info.sample_rate, usize::from(info.channels));
        let total = Some(info.total_samples);
        let ape = Self { decoder, next_block: 0, block: Vec::new(), used: 0 };
        Ok(Details { decoder: Box::new(ape), rate, channels, total })
    }
}

impl Decode for Ape {
    fn read(&mut self, samples: &mut Vec<f32>) -> Result<bool> {
        if self.used == self.block.len() {
            if self.next_block == self.decoder.total_frames() {
                return Ok(false);
            }
            // this compares the block with its own checksum
            self.block = self
                .decoder
                .decode_frame(self.next_block)
                .map_err(|error| format!("the file is damaged ({error})"))?;
            self.used = 0;
            self.next_block += 1;
        }

        let info = self.decoder.info();
        let rest = &self.block[self.used..];
        let part = &rest[..rest.len().min(PART_SAMPLES * usize::from(info.block_align))];
        self.used += part.len();

        samples.clear();
        match info.bits_per_sample {
            // these go from 0 to 255, and the larger ones from a negative number to a positive one
            8 => samples.extend(part.iter().map(|byte| (f32::from(*byte) - 128.0) / 128.0)),
            16 => samples.extend(
                part.as_chunks().0.iter().map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0),
            ),
            24 => samples.extend(
                part.as_chunks().0.iter().map(|[a, b, c]| whole(i32::from_le_bytes([0, *a, *b, *c]))),
            ),
            32 => samples
                .extend(part.as_chunks().0.iter().map(|bytes| whole(i32::from_le_bytes(*bytes)))),
            bits => return Err(format!("it has {bits}-bit sound, which this app can't read").into()),
        }
        Ok(true)
    }

    fn seek(&mut self, sample: u64) -> Result<u64> {
        let samples = u64::from(self.decoder.info().blocks_per_frame.max(1));
        self.next_block = u32::try_from(sample / samples)?.min(self.decoder.total_frames());
        self.block.clear();
        self.used = 0;
        Ok(u64::from(self.next_block) * samples)
    }

    fn is_damaged(&mut self) -> bool {
        // `read` already checked each block
        false
    }

    fn check_quickly(&mut self) -> Result<bool> {
        // the checksum in the file is for the packed bytes, so there is no need to unpack them. older
        // versions and some other programs didn't store one
        if self.decoder.info().version < 3980 || *self.decoder.stored_md5() == [0; 16] {
            return Ok(false);
        }
        match self.decoder.verify_md5() {
            Ok(true) => Ok(true),
            Ok(false) => Err("the file is damaged (it doesn't match its checksum)".into()),
            Err(error) => Err(format!("the file is damaged ({error})").into()),
        }
    }
}

fn whole(sample: i32) -> f32 {
    sample as f32 / 2_147_483_648.0
}

/// The APE decoder takes a short read for the end of the file, but a network drive can return less
/// than was asked for.
struct FullReads(File);

impl Read for FullReads {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0;
        while filled < buffer.len() {
            match self.0.read(&mut buffer[filled..]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(filled)
    }
}

impl Seek for FullReads {
    fn seek(&mut self, place: SeekFrom) -> io::Result<u64> {
        self.0.seek(place)
    }
}
