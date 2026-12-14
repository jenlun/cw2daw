# cw2daw

[![CI](https://github.com/jenlun/cw2daw/actions/workflows/ci.yml/badge.svg)](https://github.com/jenlun/cw2daw/actions/workflows/ci.yml)
[![Release](https://github.com/jenlun/cw2daw/actions/workflows/release.yml/badge.svg)](https://github.com/jenlun/cw2daw/actions/workflows/release.yml)
[![Latest release](https://img.shields.io/github/v/release/jenlun/cw2daw)](https://github.com/jenlun/cw2daw/releases/latest)

Rescue old Cakewalk projects. `cw2daw` converts Cakewalk `.wrk` project files and `.bun`
bundles (Cakewalk for Windows and Cakewalk Pro Audio up to version 9, the 1990s) into formats
that today's music software opens:

- **[DAWproject](https://github.com/bitwig/dawproject)** (`.dawproject`): an open project
  format that Cubase, Bitwig Studio, Studio One and others can import. You get tracks, MIDI
  clips, audio clips at their original positions, tempo and time signature changes.
- **Standard MIDI File** (`.mid`): the MIDI parts with channels, programs, banks, volume and
  pan, ready for any General MIDI synth.

It doesn't need Cakewalk, runs on macOS, Linux and Windows, and converts a folder of
hundreds of projects in seconds.

## Install

### macOS: download

Get `cw2daw-<version>-macos-universal.tar.gz` from the
[latest release](https://github.com/jenlun/cw2daw/releases/latest). It runs on Apple Silicon and
Intel Macs, and is signed and notarized by Apple.

```sh
tar -xzf cw2daw-*-macos-universal.tar.gz
cd cw2daw-*-macos-universal
sudo cp cw2daw /usr/local/bin/         # optional: put it on your PATH
```

### From source (any platform)

You need Rust 1.89 or newer ([rustup.rs](https://rustup.rs)).

```sh
cargo install --git https://github.com/jenlun/cw2daw
```

Or clone the repository and run `cargo build --release`; the binary is `target/release/cw2daw`.

> **macOS with Homebrew's `rustup`:** Homebrew doesn't put `cargo` on the PATH. Add
> `export PATH="$(brew --prefix rustup)/bin:$PATH"` to `~/.zshrc`.

## Use

```sh
# Convert a folder (searched recursively). old-songs/a/b.wrk → converted/a/b.dawproject + b.mid
cw2daw convert old-songs -o converted

# Single files work too
cw2daw convert song.wrk "my bundle.bun" -o converted

# Resample audio to 48 kHz (see "Sample rate" below)
cw2daw convert old-songs -o converted --sample-rate 48000

# Find external audio for loose .wrk files (Cakewalk's WAVEDATA folder)
cw2daw convert old-songs -o converted --audio-dir /Volumes/backup/MUSIC/WAVEDATA

# Show what's inside a file
cw2daw inspect song.wrk
cw2daw inspect --chunks song.bun        # also list the raw WRK chunks
cw2daw inspect --brief old-songs/*.wrk  # one line per file
```

| Option | Effect |
|---|---|
| `-o, --output DIR` | Output folder (default `converted`). Input folders are mirrored inside it. |
| `--sample-rate HZ` | Resample all audio, e.g. `48000`. |
| `--audio-dir DIR` | Extra folder to search for external audio files. Repeatable. The input file's own folder is always searched. |
| `--no-channel-in-name` | Don't append `[ch N]` to MIDI track names. |
| `--no-dawproject`, `--no-midi` | Skip one of the outputs. |

Each file gets a status line, with warnings for anything left out. A bundle without a project
inside is written as a plain `.wav`.

## What carries over

| | `.dawproject` | `.mid` |
|---|---|---|
| Tempo and time signature changes | yes | yes |
| Title, author, copyright | yes (metadata) | title, copyright |
| Track names, mute | yes | names |
| Notes (with track transpose and velocity offset applied) | yes | yes |
| MIDI channel | per note, plus `[ch N]` in the track name | yes |
| Program, bank, volume, pan of MIDI tracks | in the track comment | yes |
| Controllers (sustain, modulation, …) | yes, as clip automation | yes |
| Pitch bend, aftertouch, sysex, text and lyrics | no | yes |
| Audio clips (bundles, or found with `--audio-dir`) | yes, one WAV per clip, sample-exact | no |
| Audio track pan | yes | no |
| Audio effects, volume envelopes, fades | no | no |

DAWproject is designed for software instruments, so it has no setting for "this track plays
GM program 62 on MIDI channel 4". That's why MIDI tracks import without an instrument; the
original setup is shown in the track name and comment. To hear the parts with their original
General MIDI sounds, import the `.mid` file too.

### External audio in loose `.wrk` files

Cakewalk kept the audio of loose `.wrk` projects in a separate `WAVEDATA` folder
(`D:\MUSIC\WAVEDATA\OV12345a.TMP` and similar). If those files are gone, only the MIDI can be
recovered, and `cw2daw` warns which files are missing. If you still have them, pass
`--audio-dir`. Bundles (`.bun`) always contain their audio.

## Importing into Cubase

DAWproject files aren't opened with **File > Open**; that greys them out. Use
**File > Import > DAWproject File…** instead (Cubase 14 and later).

### Sample rate

Cakewalk recorded at 44.1 kHz. DAWproject has no field for the project sample rate, and Cubase
doesn't convert audio imported from a DAWproject. In a 48 kHz project (Cubase's default), the
audio plays about 1.5 semitones sharp. Either:

- set the Cubase project to 44.1 kHz *before* importing (**Project > Project Setup**), or
- convert with `--sample-rate 48000`. It uses a band-limited FFT resampler
  ([rubato](https://crates.io/crates/rubato)) with TPDF dither, and clip positions and
  lengths stay exact.

To get native Cubase projects (`.cpr`), import and then save. Cubase's own format is
undocumented, so `cw2daw` doesn't write it.

## How it works

```
.wrk ──► wrk::parse ──────────────┐
                                  ├─► model::Song ─┬─► dawproject::write ─► .dawproject
.bun ──► bun::parse ─┬─ wrk4 ─────┘                └─► smf::write ────────► .mid
                     └─ audio pool ─► audio::Sources (renders regions, resamples) ─┘
```

| File | Purpose |
|---|---|
| `src/wrk.rs` | WRK reader |
| `src/bun.rs` | bundle (RIFF) reader, WAV writer |
| `src/model.rs` | format-neutral song model, tempo-map maths |
| `src/audio.rs` | finds audio sources, assembles regions, resampling |
| `src/dawproject.rs` | DAWproject writer |
| `src/smf.rs` | Standard MIDI File writer |
| `src/gm.rs` | General MIDI program names |
| `docs/FORMAT.md` | **the WRK and bundle formats, as far as they're known** |
| `schema/` | official DAWproject XML schemas, used by the tests |

New input formats only need a reader that produces a `model::Song`.

## Development

```sh
cargo test                                  # unit tests use synthetic files, no Cakewalk files needed
cargo clippy --all-targets -- -D warnings
cargo fmt
```

The schema test runs `xmllint` (part of libxml2) if it's installed and is skipped otherwise.
CI runs everything on Linux, macOS and Windows, plus a build with the minimum Rust version.

When changing the reader, check it against real projects: `cw2daw inspect --brief` shows
warnings per file, and the `project.xml` inside a `.dawproject` can be checked with
`xmllint --noout --schema schema/Project.xsd project.xml`. Findings about the format belong in
[`docs/FORMAT.md`](docs/FORMAT.md).

### Releasing

1. Bump `version` in `Cargo.toml` and run `cargo build` (updates `Cargo.lock`).
2. Optionally write `.github/release-notes/vX.Y.Z.md`; otherwise GitHub generates notes.
3. Commit, then `git tag vX.Y.Z && git push origin main vX.Y.Z`.

The [release workflow](.github/workflows/release.yml) checks that the tag matches `Cargo.toml`,
runs the tests, builds a universal macOS binary, signs it with a Developer ID (hardened runtime),
notarizes it with Apple and publishes the release with a `SHA256SUMS.txt`.

Signing needs five repository secrets (`MACOS_CERT_P12`, `MACOS_CERT_PASSWORD`, `APPLE_ID`,
`APPLE_APP_PASSWORD`, `APPLE_TEAM_ID`). [`scripts/setup-notarization.sh`](scripts/setup-notarization.sh)
sets them interactively. Without them, for example in a fork, the workflow still publishes an
ad-hoc signed binary.

## Acknowledgements

- [Drumstick](https://drumstick.sourceforge.io/) by Pedro López-Cabanillas: its WRK reader
  documents the chunk layout this project started from. No code was copied.
- [DAWproject](https://github.com/bitwig/dawproject) by Bitwig and PreSonus. The schemas in
  `schema/` are from that repository (MIT license).

## Support

If cw2daw rescued your old songs, you can [buy me a coffee](https://buymeacoffee.com/jenlun).

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your
option. Contributions are accepted under the same terms.
