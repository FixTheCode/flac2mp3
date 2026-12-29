# FLAC to MP3

A desktop app that makes MP3 files of FLAC files. Each MP3 is saved in the same folder as its FLAC, with the same name.

![FLAC to MP3 converting an album](docs/screenshot.png)

## Install

You need [Rust](https://www.rust-lang.org/tools/install) 1.92 or later.

**Mac.** Install the Xcode command line tools (`xcode-select --install`), then run:

```sh
bash build-mac.sh
```

It creates `target/release/FLAC to MP3.app`, which you can drag into Applications.

**Windows.** Install the Visual Studio C++ Build Tools, then run this in the folder that holds `Cargo.toml`:

```powershell
cargo build --release
```

It creates `target\release\flac-to-mp3.exe`.

**Linux.** Debian and Ubuntu need `build-essential libxkbcommon-x11-0`. Then run `cargo run --release`.

## Use

1. Drop FLAC files or folders on the window, or select **Add files** or **Add folder**. Folders inside a folder are included.
2. Choose the bitrate. It starts at 320 kbps, the highest that MP3 allows, each time you open the app.
3. Select **Convert**. **Stop** ends it and keeps the MP3s that are finished.

If some MP3s are already there, the app asks whether to skip or replace them. **Clear** empties the list, and deletes no files.

## What happens to your files

- The FLAC files are only read. They are never changed or deleted.
- An MP3 appears only when it is complete, so a crash can't leave half of one.
- The tags and all pictures are copied. Tags without a place of their own in an MP3, such as ReplayGain, keep their FLAC name.
- The sound of each FLAC is compared with the checksum inside it. A damaged FLAC is marked **Failed** and gets no MP3. Point at **Failed** to see the reason.

## Known limits

- An MP3 holds at most 48,000 samples a second. FLACs with more are reduced: 96 and 192 kHz to 48 kHz, and 88.2 and 176.4 kHz to 44.1 kHz.
- FLACs with more than two channels fail, because an MP3 holds at most two.
- The encoder uses its slowest and most careful setting. For faster conversions, change `Quality::Best` to `Quality::NearBest` in `src/convert.rs`.
- Several artists in one FLAC are joined with a semicolon.
- Chinese, Japanese and Korean file names are likely to appear as empty boxes, because the built-in fonts don't include those characters. The files and tags are still right.
- Dropping files doesn't work on Linux under Wayland. Use **Add files** instead.
- The app is not approved by Apple, so macOS warns about it or blocks it if you send it to someone else.

## Code

| File | Purpose |
|---|---|
| `src/main.rs` | The window and its controls |
| `src/folders.rs` | Finds the FLAC files in folders |
| `src/batch.rs` | Converts several files at the same time |
| `src/convert.rs` | Makes one MP3 of one FLAC |
| `src/tags.rs` | Copies the tags and pictures |
| `src/awake.rs` | Keeps the computer awake during a conversion |
| `build.rs` | Puts the icon in the Windows `.exe` |
| `build-mac.sh` | Builds the Mac app |

Run the tests with `cargo test`. They need `ffmpeg`, and make their own music.

## License

[MIT](LICENSE). The MP3 encoder, [LAME](https://lame.sourceforge.io), is built into the app and has the LGPL licence, which adds conditions if you give the app to others.
