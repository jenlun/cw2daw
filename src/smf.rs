//! Standard MIDI File (type 1) writer.

use crate::model::*;

fn vlq(mut v: u32, out: &mut Vec<u8>) {
    let mut buf = [0u8; 5];
    let mut i = buf.len() - 1;
    buf[i] = (v & 0x7F) as u8;
    v >>= 7;
    while v > 0 {
        i -= 1;
        buf[i] = (v & 0x7F) as u8 | 0x80;
        v >>= 7;
    }
    out.extend_from_slice(&buf[i..]);
}

/// Events for one SMF track: (tick, sort priority, bytes). Lower priority sorts first at
/// equal ticks so note-offs precede note-ons and setup precedes notes.
type Ev = (u32, u8, Vec<u8>);

fn meta(kind: u8, data: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFF, kind];
    vlq(data.len() as u32, &mut v);
    v.extend_from_slice(data);
    v
}

fn text_meta(kind: u8, s: &str) -> Vec<u8> {
    // SMF text has no defined encoding; Latin-1/Windows-1252 matches what Cakewalk wrote.
    let (bytes, _, _) = encoding_rs::WINDOWS_1252.encode(s);
    meta(kind, &bytes)
}

fn encode_track(mut evs: Vec<Ev>) -> Vec<u8> {
    evs.sort_by_key(|e| (e.0, e.1));
    let mut body = Vec::new();
    let mut last = 0;
    for (tick, _, bytes) in evs {
        vlq(tick - last, &mut body);
        body.extend_from_slice(&bytes);
        last = tick;
    }
    body.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);
    let mut out = b"MTrk".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

pub fn clamp7(v: i32) -> u8 {
    v.clamp(0, 127) as u8
}

pub fn write(song: &Song) -> Vec<u8> {
    let mut tracks = Vec::new();

    let mut conductor: Vec<Ev> = Vec::new();
    if let Some(t) = &song.title {
        conductor.push((0, 0, text_meta(0x03, t)));
    }
    if let Some(c) = &song.copyright {
        conductor.push((0, 0, text_meta(0x02, c)));
    }
    for t in &song.tempos {
        let us = (60_000_000.0 / t.bpm).round() as u32;
        conductor.push((t.tick, 1, meta(0x51, &us.to_be_bytes()[1..])));
    }
    for m in &song.meters {
        let dd = m.denominator.max(1).trailing_zeros() as u8;
        conductor.push((m.tick, 1, meta(0x58, &[m.numerator, dd, 24, 8])));
    }
    tracks.push(encode_track(conductor));

    for t in song.tracks.iter().filter(|t| !t.midi_clips.is_empty()) {
        let mut evs: Vec<Ev> = Vec::new();
        evs.push((0, 0, text_meta(0x03, &track_name(t))));
        evs.push((0, 0, meta(0x21, &[t.port & 0x7F])));
        let chan_of = |c: u8| t.channel.unwrap_or(c) & 0x0F;
        let first_chan = t
            .midi_clips
            .iter()
            .flat_map(|c| &c.events)
            .find_map(|e| match e.kind {
                MidiKind::Note { channel, .. }
                | MidiKind::Controller { channel, .. }
                | MidiKind::Program { channel, .. } => Some(channel),
                _ => None,
            })
            .unwrap_or(0);
        let ch = chan_of(first_chan);
        if let Some(bank) = t.bank {
            evs.push((0, 1, vec![0xB0 | ch, 0, ((bank >> 7) & 0x7F) as u8]));
            evs.push((0, 1, vec![0xB0 | ch, 32, (bank & 0x7F) as u8]));
        }
        if let Some(p) = t.patch {
            evs.push((0, 2, vec![0xC0 | ch, p]));
        }
        if let Some(v) = t.volume {
            evs.push((0, 2, vec![0xB0 | ch, 7, v]));
        }
        if let Some(p) = t.pan {
            evs.push((0, 2, vec![0xB0 | ch, 10, p]));
        }
        for clip in &t.midi_clips {
            for e in &clip.events {
                let tick = e.tick;
                match &e.kind {
                    MidiKind::Note {
                        channel,
                        key,
                        velocity,
                        duration,
                    } => {
                        let c = chan_of(*channel);
                        let k = clamp7(*key as i32 + t.key_offset as i32);
                        let v = clamp7(*velocity as i32 + t.vel_offset as i32).max(1);
                        evs.push((tick, 4, vec![0x90 | c, k, v]));
                        evs.push((tick + (*duration).max(1), 3, vec![0x80 | c, k, 0]));
                    }
                    MidiKind::Controller {
                        channel,
                        controller,
                        value,
                    } => {
                        evs.push((tick, 3, vec![0xB0 | chan_of(*channel), *controller, *value]));
                    }
                    MidiKind::Program { channel, program } => {
                        evs.push((tick, 3, vec![0xC0 | chan_of(*channel), *program]));
                    }
                    MidiKind::PitchBend { channel, value } => {
                        let v = (*value as i32 + 8192).clamp(0, 16383) as u16;
                        let bytes =
                            vec![0xE0 | chan_of(*channel), (v & 0x7F) as u8, (v >> 7) as u8];
                        evs.push((tick, 3, bytes));
                    }
                    MidiKind::ChannelPressure { channel, value } => {
                        evs.push((tick, 3, vec![0xD0 | chan_of(*channel), *value]));
                    }
                    MidiKind::PolyPressure {
                        channel,
                        key,
                        value,
                    } => {
                        evs.push((tick, 3, vec![0xA0 | chan_of(*channel), *key, *value]));
                    }
                    MidiKind::Sysex(data) => {
                        let body = data.strip_prefix(&[0xF0]).unwrap_or(data);
                        if !body.is_empty() {
                            let mut v = vec![0xF0];
                            vlq(body.len() as u32, &mut v);
                            v.extend_from_slice(body);
                            evs.push((tick, 3, v));
                        }
                    }
                    MidiKind::Text { kind, text } => {
                        let k = if *kind == 2 { 0x05 } else { 0x01 };
                        evs.push((tick, 3, text_meta(k, text)));
                    }
                }
            }
        }
        tracks.push(encode_track(evs));
    }

    let mut out = b"MThd".to_vec();
    out.extend_from_slice(&6u32.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&(tracks.len() as u16).to_be_bytes());
    out.extend_from_slice(&song.ppq.to_be_bytes());
    for t in tracks {
        out.extend_from_slice(&t);
    }
    out
}

pub fn track_name(t: &Track) -> String {
    if t.name.is_empty() {
        format!("Track {}", t.number as u32 + 1)
    } else {
        t.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_header_tracks_and_note_pairs() {
        let mut song = Song {
            ppq: 96,
            tempos: vec![Tempo {
                tick: 0,
                bpm: 100.0,
            }],
            ..Default::default()
        };
        song.tracks.push(Track {
            name: "Lead".into(),
            channel: Some(3),
            patch: Some(80),
            key_offset: 12,
            midi_clips: vec![MidiClip {
                name: String::new(),
                events: vec![MidiEvent {
                    tick: 0,
                    kind: MidiKind::Note {
                        channel: 0,
                        key: 60,
                        velocity: 90,
                        duration: 48,
                    },
                }],
            }],
            ..Default::default()
        });
        song.finish();
        let f = write(&song);
        assert_eq!(&f[..4], b"MThd");
        assert_eq!(
            u16::from_be_bytes([f[10], f[11]]),
            2,
            "conductor + one track"
        );
        assert_eq!(u16::from_be_bytes([f[12], f[13]]), 96);
        // Program change, note on and note off on the forced channel, transposed by 12.
        let has = |pat: &[u8]| f.windows(pat.len()).any(|w| w == pat);
        assert!(has(&[0xC3, 80]));
        assert!(has(&[0x93, 72, 90]));
        assert!(has(&[0x30, 0x83, 72, 0]), "note off 48 ticks later");
        // Tempo: 600000 us per quarter.
        assert!(has(&[0xFF, 0x51, 3, 0x09, 0x27, 0xC0]));
    }

    #[test]
    fn vlq_encoding() {
        let enc = |v| {
            let mut o = Vec::new();
            vlq(v, &mut o);
            o
        };
        assert_eq!(enc(0), [0]);
        assert_eq!(enc(0x7F), [0x7F]);
        assert_eq!(enc(0x80), [0x81, 0x00]);
        assert_eq!(enc(0x0FFF_FFFF), [0xFF, 0xFF, 0xFF, 0x7F]);
    }
}
