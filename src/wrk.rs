//! Reader for Cakewalk `.wrk` project files (file format 2.0 and 3.0, up to Pro Audio 9).
//!
//! Layout: `"CAKEWALK" 0x1A minor major`, then chunks of `id:u8 len:u32 data[len]` until id 0xFF.
//! See docs/FORMAT.md for what is known about each chunk.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

use crate::bytes::{Reader, decode_str};
use crate::model::*;

pub const MAGIC: &[u8] = b"CAKEWALK";

mod chunk {
    pub const TRACK: u8 = 1;
    pub const STREAM: u8 = 2;
    pub const TEMPO: u8 = 4;
    pub const METER: u8 = 5;
    pub const COMMENTS: u8 = 8;
    pub const TIMEBASE: u8 = 10;
    pub const TRKPATCH: u8 = 14;
    pub const NTEMPO: u8 = 15;
    pub const TRKVOL: u8 = 19;
    pub const METERKEY: u8 = 23;
    pub const TRKNAME: u8 = 24;
    pub const VARIABLE: u8 = 26;
    pub const TRKBANK: u8 = 30;
    pub const AUDIO: u8 = 33;
    pub const NTRACK: u8 = 36;
    pub const NSTREAM: u8 = 45;
    pub const END: u8 = 0xFF;
}

/// Chunk-level view of a file, used by `inspect`.
pub struct RawChunk<'a> {
    pub id: u8,
    pub offset: usize,
    pub data: &'a [u8],
}

pub struct Header {
    pub major: u8,
    pub minor: u8,
}

pub fn read_chunks(data: &[u8]) -> Result<(Header, Vec<RawChunk<'_>>)> {
    if !data.starts_with(MAGIC) || data.len() < 11 {
        bail!("not a Cakewalk WRK file");
    }
    let header = Header {
        minor: data[9],
        major: data[10],
    };
    let mut r = Reader::new(data);
    r.skip(11)?;
    let mut chunks = Vec::new();
    while !r.is_empty() {
        let offset = r.pos();
        let id = r.u8()?;
        if id == chunk::END {
            break;
        }
        let len = r.u32()? as usize;
        let data = r
            .bytes(len)
            .with_context(|| format!("chunk {id} at {offset:#x}"))?;
        chunks.push(RawChunk { id, offset, data });
    }
    Ok((header, chunks))
}

#[derive(Default)]
struct Builder {
    song: Song,
    tracks: BTreeMap<u16, Track>,
    /// (1-based measure, numerator, denominator)
    meters: Vec<(u16, u8, u8)>,
    /// Statuses we could not decode, with counts (for diagnostics).
    unknown_status: BTreeMap<u8, usize>,
}

impl Builder {
    fn track(&mut self, n: u16) -> &mut Track {
        self.tracks.entry(n).or_insert_with(|| Track {
            number: n,
            ..Default::default()
        })
    }

    fn warn(&mut self, msg: String) {
        self.song.warnings.push(msg);
    }
}

pub fn parse(data: &[u8]) -> Result<Song> {
    let (_header, chunks) = read_chunks(data)?;
    let mut b = Builder::default();
    for c in &chunks {
        let res = match c.id {
            chunk::TIMEBASE => Reader::new(c.data).u16().map(|v| b.song.ppq = v),
            chunk::VARIABLE => {
                parse_variable(&mut b, c.data);
                Ok(())
            }
            chunk::COMMENTS => parse_comments(&mut b, c.data),
            chunk::NTEMPO => parse_tempo(&mut b, c.data, 100.0),
            chunk::TEMPO => parse_tempo(&mut b, c.data, 1.0),
            chunk::METERKEY => parse_meterkey(&mut b, c.data),
            chunk::METER => parse_meter(&mut b, c.data),
            chunk::NTRACK => parse_ntrack(&mut b, c.data),
            chunk::TRACK => parse_track(&mut b, c.data),
            chunk::TRKNAME => parse_trkname(&mut b, c.data),
            chunk::TRKPATCH => parse_trkpatch(&mut b, c.data),
            chunk::TRKVOL => parse_trkvol(&mut b, c.data),
            chunk::TRKBANK => parse_trkbank(&mut b, c.data),
            chunk::NSTREAM => parse_nstream(&mut b, c.data),
            chunk::STREAM => parse_stream(&mut b, c.data),
            chunk::AUDIO => parse_audio_table(&mut b, c.data),
            _ => Ok(()),
        };
        if let Err(e) = res {
            b.warn(format!("chunk {} at {:#x}: {e:#}", c.id, c.offset));
        }
    }

    for (status, n) in std::mem::take(&mut b.unknown_status) {
        b.warn(format!(
            "{n} stream(s) cut short at unknown event status {status:#04x}"
        ));
    }
    let ppq = if b.song.ppq == 0 { 120 } else { b.song.ppq };
    b.meters.sort_by_key(|m| m.0);
    for &(measure, num, den) in &b.meters {
        let tick = Song::measure_to_tick(&b.meters, ppq, measure);
        b.song.meters.push(Meter {
            tick,
            numerator: num,
            denominator: den,
        });
    }
    let mut song = b.song;
    song.tracks = b.tracks.into_values().collect();
    for t in &mut song.tracks {
        t.is_audio = t.is_audio || !t.audio_clips.is_empty();
    }
    song.finish();
    Ok(song)
}

fn parse_variable(b: &mut Builder, d: &[u8]) {
    if d.len() < 32 {
        return;
    }
    let name = decode_str(&d[..32]);
    let value = decode_str(&d[32..]);
    if value.is_empty() {
        return;
    }
    match name.as_str() {
        "Title" if value != "untitled" => b.song.title = Some(value),
        "Author" => b.song.author = Some(value),
        "Copyright" => b.song.copyright = Some(value),
        _ => {}
    }
}

fn parse_comments(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    let len = r.u16()? as usize;
    let text = decode_str(r.bytes(len.min(r.remaining()))?);
    if !text.is_empty() {
        b.song.comments = Some(text.replace('\r', ""));
    }
    Ok(())
}

/// TEMPO (bpm) and NTEMPO (bpm * 100): count u16, then {tick u32, gap 4, tempo u16, gap 8}.
fn parse_tempo(b: &mut Builder, d: &[u8], divisor: f64) -> Result<()> {
    let mut r = Reader::new(d);
    let count = r.u16()?;
    for _ in 0..count {
        let tick = r.u32()?;
        r.skip(4)?;
        let tempo = r.u16()? as f64 / divisor;
        r.skip(8)?;
        if tempo > 0.0 {
            b.song.tempos.push(Tempo { tick, bpm: tempo });
        }
    }
    Ok(())
}

/// METERKEY: count u16, then {measure u16 (1-based), numerator u8, log2(denominator) u8, key i8}.
fn parse_meterkey(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    let count = r.u16()?;
    for _ in 0..count {
        let measure = r.u16()?;
        let num = r.u8()?;
        let den = 1u8.checked_shl(r.u8()? as u32).unwrap_or(4);
        r.skip(1)?;
        b.meters.push((measure, num, den));
    }
    Ok(())
}

/// METER (old): count u16, then {gap 4, measure u16, numerator u8, log2(denominator) u8, gap 4}.
fn parse_meter(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    let count = r.u16()?;
    for _ in 0..count {
        r.skip(4)?;
        let measure = r.u16()?;
        let num = r.u8()?;
        let den = 1u8.checked_shl(r.u8()? as u32).unwrap_or(4);
        r.skip(4)?;
        b.meters.push((measure, num, den));
    }
    Ok(())
}

fn opt_u8(v: i16) -> Option<u8> {
    (0..=127).contains(&v).then_some(v as u8)
}

fn opt_channel(v: i8) -> Option<u8> {
    (0..=15).contains(&v).then_some(v as u8)
}

/// NTRACK: track u16, name (u8 len), bank i16, patch i16, vol i16, pan i16, key i8, vel i8,
/// gap 7, port u8, channel i8, muted u8, ...
fn parse_ntrack(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    let n = r.u16()?;
    let len = r.u8()? as usize;
    let name = decode_str(r.bytes(len)?);
    let bank = r.i16()?;
    let patch = r.i16()?;
    let vol = r.i16()?;
    let pan = r.i16()?;
    let key = r.i8()?;
    let vel = r.i8()?;
    r.skip(7)?;
    let port = r.u8()?;
    let channel = r.i8()?;
    let muted = r.u8()? != 0;
    let t = b.track(n);
    t.name = name;
    t.bank = (bank >= 0).then_some(bank as u16);
    t.patch = opt_u8(patch);
    t.volume = opt_u8(vol);
    t.pan = opt_u8(pan);
    t.key_offset = key;
    t.vel_offset = vel;
    t.port = port;
    t.is_audio = port == 0xFF;
    t.channel = if t.is_audio {
        None
    } else {
        opt_channel(channel)
    };
    t.muted = muted;
    Ok(())
}

/// TRACK (old): track u16, two names (u8 len each), channel i8, key i8, vel i8, port u8,
/// selected u8, muted u8, loop u8 (trailing fields may be missing).
fn parse_track(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    let n = r.u16()?;
    let mut names = Vec::new();
    for _ in 0..2 {
        let len = r.u8()? as usize;
        names.push(decode_str(r.bytes(len)?));
    }
    let channel = r.i8().unwrap_or(-1);
    let key = r.i8().unwrap_or(0);
    let vel = r.i8().unwrap_or(0);
    let port = r.u8().unwrap_or(0);
    let _selected = r.u8().unwrap_or(0);
    let muted = r.u8().unwrap_or(0) != 0;
    let t = b.track(n);
    if t.name.is_empty() {
        t.name = names
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
    }
    t.channel = opt_channel(channel);
    t.key_offset = key;
    t.vel_offset = vel;
    t.port = port;
    t.muted = muted;
    Ok(())
}

fn parse_trkname(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    let n = r.u16()?;
    let len = r.u8()? as usize;
    let name = decode_str(r.bytes(len)?);
    if !name.is_empty() {
        b.track(n).name = name;
    }
    Ok(())
}

fn parse_trkpatch(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    let n = r.u16()?;
    let patch = r.u8()?;
    b.track(n).patch = (patch < 128).then_some(patch);
    Ok(())
}

fn parse_trkvol(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    let n = r.u16()?;
    let vol = r.i16()?;
    let pan = r.i16()?;
    let t = b.track(n);
    t.volume = opt_u8(vol);
    t.pan = opt_u8(pan);
    Ok(())
}

fn parse_trkbank(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    let n = r.u16()?;
    let bank = r.i16()?;
    b.track(n).bank = (bank >= 0).then_some(bank as u16);
    Ok(())
}

/// STREAM (old): track u16, count u16, then fixed 8-byte events
/// {tick u24, status u8, data1 u8, data2 u8, duration u16}.
fn parse_stream(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    let n = r.u16()?;
    let count = r.u16()?;
    let mut clip = MidiClip::default();
    for _ in 0..count {
        let tick = r.u24()?;
        let status = r.u8()?;
        let d1 = r.u8()?;
        let d2 = r.u8()?;
        let dur = r.u16()?;
        if let Some(kind) = channel_event(status, d1, d2, dur as u32) {
            clip.events.push(MidiEvent { tick, kind });
        }
    }
    b.track(n).midi_clips.push(clip);
    Ok(())
}

fn channel_event(status: u8, d1: u8, d2: u8, dur: u32) -> Option<MidiKind> {
    let channel = status & 0x0F;
    let (d1, d2) = (d1 & 0x7F, d2 & 0x7F);
    Some(match status & 0xF0 {
        0x90 => MidiKind::Note {
            channel,
            key: d1,
            velocity: d2,
            duration: dur,
        },
        0xA0 => MidiKind::PolyPressure {
            channel,
            key: d1,
            value: d2,
        },
        0xB0 => MidiKind::Controller {
            channel,
            controller: d1,
            value: d2,
        },
        0xC0 => MidiKind::Program {
            channel,
            program: d1,
        },
        0xD0 => MidiKind::ChannelPressure { channel, value: d1 },
        0xE0 => MidiKind::PitchBend {
            channel,
            value: ((d2 as i16) << 7 | d1 as i16) - 8192,
        },
        _ => return None,
    })
}

/// NSTREAM: track u16, name (u8 len), count u32, then variable-length events
/// starting with {tick u24, status u8}.
fn parse_nstream(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    let n = r.u16()?;
    let len = r.u8()? as usize;
    let name = decode_str(r.bytes(len)?);
    let count = r.u32()?;
    let mut clip = MidiClip {
        name: name.clone(),
        events: Vec::new(),
    };
    let mut audio = Vec::new();
    for _ in 0..count {
        let tick = r.u24()?;
        let status = r.u8()?;
        let kind = match status {
            0x90..=0x9F => {
                let key = r.u8()?;
                let vel = r.u8()?;
                let dur = r.u16()?;
                channel_event(status, key, vel, dur as u32)
            }
            0xA0..=0xBF | 0xE0..=0xEF => {
                let d1 = r.u8()?;
                let d2 = r.u8()?;
                channel_event(status, d1, d2, 0)
            }
            0xC0..=0xDF => {
                let d1 = r.u8()?;
                channel_event(status, d1, 0, 0)
            }
            // Text (1), lyric (2), MCI command (3): len u32 + text.
            1..=3 => {
                let len = r.u32()? as usize;
                let text = decode_str(r.bytes(len)?);
                Some(MidiKind::Text { kind: status, text })
            }
            // Audio ("Wave") event.
            4 => {
                let sample_pos = r.u32()? as u64;
                let _unknown = r.u32()?;
                let len = r.u32()? as usize;
                let clip_name = decode_str(r.bytes(len)?);
                r.skip(4)?;
                let region = r.u32()?;
                audio.push(AudioClip {
                    name: if clip_name.is_empty() {
                        name.clone()
                    } else {
                        clip_name
                    },
                    tick,
                    sample_pos,
                    region,
                });
                None
            }
            // Expression mark: code u16, len u32, text.
            5 => {
                r.skip(2)?;
                let len = r.u32()? as usize;
                r.skip(len)?;
                None
            }
            // Hairpin: code u16, dur u16, gap 4.
            6 => {
                r.skip(8)?;
                None
            }
            // System exclusive: bank u8, len u16, data.
            8 => {
                r.skip(1)?;
                let len = r.u16()? as usize;
                Some(MidiKind::Sysex(r.bytes(len)?.to_vec()))
            }
            other => {
                *b.unknown_status.entry(other).or_default() += 1;
                break;
            }
        };
        if let Some(kind) = kind {
            clip.events.push(MidiEvent { tick, kind });
        }
    }
    let t = b.track(n);
    t.midi_clips.push(clip);
    t.audio_clips.extend(audio);
    Ok(())
}

/// Audio table: "aud1", size u32, count u32, then per region:
/// {id u32, nseg u32, nseg × {source u32, region_offset u32, source_offset u32, length u32}}.
/// Followed by "fref", count u32, then per file two strings {len u32, bytes}: a short name and a
/// full path (bundles use name "**" and an empty path, meaning the bundle's own audio).
fn parse_audio_table(b: &mut Builder, d: &[u8]) -> Result<()> {
    let mut r = Reader::new(d);
    if r.bytes(4)? != b"aud1" {
        bail!("audio chunk without aud1 tag");
    }
    r.skip(4)?;
    let count = r.u32()?;
    for _ in 0..count {
        let id = r.u32()?;
        let nseg = r.u32()?;
        let mut segments = Vec::new();
        for _ in 0..nseg {
            segments.push(AudioSegment {
                source: r.u32()?,
                region_offset: r.u32()?,
                source_offset: r.u32()?,
                length: r.u32()?,
            });
        }
        b.song
            .audio_regions
            .insert(id, AudioRegion { id, segments });
    }
    if r.remaining() >= 8 && r.bytes(4)? == b"fref" {
        let count = r.u32()?;
        for i in 0..count {
            let len = r.u32()? as usize;
            let name = decode_str(r.bytes(len)?);
            let len = r.u32()? as usize;
            let path = decode_str(r.bytes(len)?);
            let full = if path.is_empty() { name } else { path };
            b.song.audio_files.insert(i + 1, full);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{P, WrkBuilder, ntrack};

    /// A v3 file with one MIDI track and one audio track, like a bundle's embedded project.
    fn v3_file() -> Vec<u8> {
        let stream = P::default()
            .u16(0)
            .str8("Take 1")
            .u32(6)
            .u24(0)
            .u8(0x91)
            .u8(60)
            .u8(100)
            .u16(120) // note C4, ch 2
            .u24(0)
            .u8(0xB1)
            .u8(7)
            .u8(90) // volume
            .u24(10)
            .u8(0xC1)
            .u8(5) // program
            .u24(20)
            .u8(0xE1)
            .u8(0)
            .u8(64) // pitch bend centre
            .u24(30)
            .u8(0xE1)
            .u8(127)
            .u8(127) // pitch bend max
            .u24(240)
            .u8(1)
            .str32("hello") // text
            .0;
        let audio_stream = P::default()
            .u16(1)
            .str8("Audio")
            .u32(1)
            .u24(480)
            .u8(4)
            .u32(88200)
            .u32(0)
            .str32("Take5/0")
            .bytes(&[0, 0x40, 0, 0])
            .u32(0xABC)
            .0;
        let aud1 = P::default()
            .bytes(b"aud1")
            .u32(0)
            .u32(1)
            .u32(0xABC)
            .u32(2) // region with two segments
            .u32(1)
            .u32(0)
            .u32(100)
            .u32(50)
            .u32(1)
            .u32(50)
            .u32(0)
            .u32(10)
            .bytes(b"fref")
            .u32(1)
            .str32("**")
            .u32(0)
            .0;
        let mut title = [0u8; 32];
        title[..5].copy_from_slice(b"Title");
        WrkBuilder::new(3)
            .chunk(chunk::TIMEBASE, &P::default().u16(120).0)
            .chunk(
                chunk::VARIABLE,
                &P::default().bytes(&title).bytes(b"My Song").0,
            )
            .chunk(
                chunk::NTEMPO,
                &P::default()
                    .u16(2)
                    .u32(0)
                    .u32(0)
                    .u16(12000)
                    .bytes(&[0; 8])
                    .u32(960)
                    .u32(0)
                    .u16(6000)
                    .bytes(&[0; 8])
                    .0,
            )
            // 3/4 from measure 1, 4/4 from measure 3
            .chunk(
                chunk::METERKEY,
                &P::default()
                    .u16(2)
                    .u16(1)
                    .u8(3)
                    .u8(2)
                    .u8(0)
                    .u16(3)
                    .u8(4)
                    .u8(2)
                    .u8(0)
                    .0,
            )
            .chunk(chunk::AUDIO, &aud1)
            .chunk(chunk::NTRACK, &ntrack(0, "Bass", 33, 0, 1))
            .chunk(chunk::NSTREAM, &stream)
            .chunk(chunk::NTRACK, &ntrack(1, "Vox", -1, 0xFF, 0))
            .chunk(chunk::NSTREAM, &audio_stream)
            .build()
    }

    #[test]
    fn parses_v3_project() {
        let s = parse(&v3_file()).unwrap();
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(s.title.as_deref(), Some("My Song"));
        assert_eq!(s.ppq, 120);
        assert_eq!(s.tempos.len(), 2);
        assert_eq!((s.tempos[1].tick, s.tempos[1].bpm), (960, 60.0));
        // Measure 3 starts after two 3/4 bars: 2 * 3 * 120 ticks.
        assert_eq!(s.meters.len(), 2);
        assert_eq!((s.meters[1].tick, s.meters[1].numerator), (720, 4));

        let bass = &s.tracks[0];
        assert_eq!(
            (bass.name.as_str(), bass.patch, bass.channel, bass.is_audio),
            ("Bass", Some(33), Some(1), false)
        );
        let ev = &bass.midi_clips[0].events;
        assert_eq!(ev.len(), 6);
        assert!(matches!(
            ev[0].kind,
            MidiKind::Note {
                channel: 1,
                key: 60,
                velocity: 100,
                duration: 120
            }
        ));
        assert!(matches!(
            ev[1].kind,
            MidiKind::Controller {
                controller: 7,
                value: 90,
                ..
            }
        ));
        assert!(matches!(ev[2].kind, MidiKind::Program { program: 5, .. }));
        assert!(matches!(ev[3].kind, MidiKind::PitchBend { value: 0, .. }));
        assert!(matches!(
            ev[4].kind,
            MidiKind::PitchBend { value: 8191, .. }
        ));
        assert!(matches!(&ev[5].kind, MidiKind::Text { kind: 1, text } if text == "hello"));

        let vox = &s.tracks[1];
        assert!(vox.is_audio);
        assert_eq!(vox.channel, None);
        let clip = &vox.audio_clips[0];
        assert_eq!(
            (clip.name.as_str(), clip.tick, clip.sample_pos, clip.region),
            ("Take5/0", 480, 88200, 0xABC)
        );
        let region = &s.audio_regions[&0xABC];
        assert_eq!(region.segments.len(), 2);
        assert_eq!(region.length(), 60);
        assert_eq!(s.audio_files[&1], "**");
    }

    #[test]
    fn parses_v2_project() {
        let stream = P::default()
            .u16(0)
            .u16(2)
            .u24(0)
            .u8(0x99)
            .u8(36)
            .u8(100)
            .u16(60)
            .u24(96)
            .u8(0xB9)
            .u8(10)
            .u8(20)
            .u16(0)
            .0;
        let track = P::default()
            .u16(0)
            .str8("kick           ")
            .str8("     ")
            .u8(9)
            .u8(0)
            .u8(0)
            .u8(0)
            .u8(0)
            .0;
        let file = WrkBuilder::new(2)
            .chunk(chunk::TIMEBASE, &P::default().u16(192).0)
            .chunk(
                chunk::TEMPO,
                &P::default().u16(1).u32(0).u32(0).u16(95).bytes(&[0; 8]).0,
            )
            .chunk(
                chunk::METER,
                &P::default().u16(1).u32(0).u16(1).u8(6).u8(3).u32(0).0,
            )
            .chunk(chunk::TRACK, &track)
            .chunk(chunk::STREAM, &stream)
            .chunk(chunk::TRKPATCH, &P::default().u16(0).u8(0).u8(0).0)
            .build();
        let s = parse(&file).unwrap();
        assert_eq!((s.ppq, s.tempos[0].bpm), (192, 95.0));
        assert_eq!((s.meters[0].numerator, s.meters[0].denominator), (6, 8));
        let t = &s.tracks[0];
        assert_eq!(
            (t.name.as_str(), t.channel, t.patch),
            ("kick", Some(9), Some(0))
        );
        assert_eq!(t.midi_clips[0].events.len(), 2);
    }

    #[test]
    fn unknown_event_keeps_earlier_events_and_warns() {
        let stream = P::default()
            .u16(0)
            .str8("")
            .u32(3)
            .u24(0)
            .u8(0x90)
            .u8(60)
            .u8(100)
            .u16(10)
            .u24(5)
            .u8(0x42) // unknown status
            .0;
        let s = parse(&WrkBuilder::new(3).chunk(chunk::NSTREAM, &stream).build()).unwrap();
        assert_eq!(s.tracks[0].midi_clips[0].events.len(), 1);
        assert!(
            s.warnings.iter().any(|w| w.contains("0x42")),
            "{:?}",
            s.warnings
        );
    }

    #[test]
    fn truncated_chunk_is_an_error() {
        let mut f = WrkBuilder::new(3).chunk(chunk::TIMEBASE, &[120, 0]).build();
        f.truncate(f.len() - 3);
        assert!(parse(&f).is_err());
        assert!(parse(b"RIFF....").is_err());
    }
}
