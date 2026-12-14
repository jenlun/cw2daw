//! Format-neutral song model. Readers (WRK today, other formats later) produce a `Song`;
//! writers (DAWproject, SMF) consume it.

use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub struct Song {
    pub title: Option<String>,
    pub author: Option<String>,
    pub copyright: Option<String>,
    pub comments: Option<String>,
    /// Ticks per quarter note.
    pub ppq: u16,
    /// Sorted by tick. Always at least one entry after `Song::finish`.
    pub tempos: Vec<Tempo>,
    /// Sorted by tick. Always at least one entry after `Song::finish`.
    pub meters: Vec<Meter>,
    pub tracks: Vec<Track>,
    /// Audio regions referenced by `AudioClip::region`, keyed by id.
    pub audio_regions: BTreeMap<u32, AudioRegion>,
    /// Names of external audio files (WRK `fref` table), keyed by source index.
    pub audio_files: BTreeMap<u32, String>,
    /// Non-fatal problems found while reading.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Tempo {
    pub tick: u32,
    pub bpm: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct Meter {
    pub tick: u32,
    pub numerator: u8,
    pub denominator: u8,
}

#[derive(Debug, Default)]
pub struct Track {
    pub number: u16,
    pub name: String,
    pub is_audio: bool,
    /// Forced output channel (0-15); `None` keeps each event's own channel.
    pub channel: Option<u8>,
    pub port: u8,
    pub bank: Option<u16>,
    pub patch: Option<u8>,
    /// MIDI volume 0-127.
    pub volume: Option<u8>,
    /// MIDI pan 0-127 (64 = centre).
    pub pan: Option<u8>,
    /// Track transpose in semitones.
    pub key_offset: i8,
    /// Added to every note velocity.
    pub vel_offset: i8,
    pub muted: bool,
    pub midi_clips: Vec<MidiClip>,
    pub audio_clips: Vec<AudioClip>,
}

#[derive(Debug, Default)]
pub struct MidiClip {
    pub name: String,
    /// Absolute song ticks, sorted.
    pub events: Vec<MidiEvent>,
}

#[derive(Debug, Clone)]
pub struct MidiEvent {
    pub tick: u32,
    pub kind: MidiKind,
}

#[derive(Debug, Clone)]
pub enum MidiKind {
    Note {
        channel: u8,
        key: u8,
        velocity: u8,
        duration: u32,
    },
    Controller {
        channel: u8,
        controller: u8,
        value: u8,
    },
    Program {
        channel: u8,
        program: u8,
    },
    /// -8192..=8191
    PitchBend {
        channel: u8,
        value: i16,
    },
    ChannelPressure {
        channel: u8,
        value: u8,
    },
    PolyPressure {
        channel: u8,
        key: u8,
        value: u8,
    },
    Sysex(Vec<u8>),
    /// `kind`: 1 = text, 2 = lyric, 3 = MCI command (Cakewalk string table).
    Text {
        kind: u8,
        text: String,
    },
}

#[derive(Debug, Clone)]
pub struct AudioClip {
    pub name: String,
    pub tick: u32,
    /// Absolute song position in samples (at the source sample rate).
    pub sample_pos: u64,
    pub region: u32,
}

/// A piece of audio assembled from one or more ranges of source audio.
#[derive(Debug, Clone)]
pub struct AudioRegion {
    pub id: u32,
    pub segments: Vec<AudioSegment>,
}

#[derive(Debug, Clone, Copy)]
pub struct AudioSegment {
    pub source: u32,
    /// Start of this segment within the region, in samples.
    pub region_offset: u32,
    /// Start within the source audio, in samples.
    pub source_offset: u32,
    pub length: u32,
}

impl AudioRegion {
    pub fn length(&self) -> u64 {
        self.segments
            .iter()
            .map(|s| s.region_offset as u64 + s.length as u64)
            .max()
            .unwrap_or(0)
    }
}

impl Song {
    /// Sort everything and fill in defaults so writers can rely on invariants.
    pub fn finish(&mut self) {
        if self.ppq == 0 {
            self.ppq = 120;
        }
        // Stable sort, then keep the last entry for each tick (files may carry old + new chunks).
        self.tempos.sort_by_key(|t| t.tick);
        self.tempos.dedup_by(|later, earlier| {
            let same = later.tick == earlier.tick;
            if same {
                *earlier = *later;
            }
            same
        });
        self.meters.sort_by_key(|m| m.tick);
        self.meters.dedup_by(|later, earlier| {
            let same = later.tick == earlier.tick;
            if same {
                *earlier = *later;
            }
            same
        });
        if self.tempos.first().is_none_or(|t| t.tick != 0) {
            let bpm = self.tempos.first().map_or(120.0, |t| t.bpm);
            self.tempos.insert(0, Tempo { tick: 0, bpm });
        }
        if self.meters.first().is_none_or(|m| m.tick != 0) {
            self.meters.insert(
                0,
                Meter {
                    tick: 0,
                    numerator: 4,
                    denominator: 4,
                },
            );
        }
        for t in &mut self.tracks {
            for c in &mut t.midi_clips {
                c.events.sort_by_key(|e| e.tick);
            }
            t.midi_clips.retain(|c| !c.events.is_empty());
            t.midi_clips.sort_by_key(|c| c.events[0].tick);
            t.audio_clips.sort_by_key(|c| c.sample_pos);
        }
    }

    pub fn ticks_to_beats(&self, tick: u32) -> f64 {
        tick as f64 / self.ppq as f64
    }

    /// Converts a tick position to seconds using the tempo map.
    pub fn ticks_to_seconds(&self, tick: u32) -> f64 {
        let mut secs = 0.0;
        let mut last_tick = 0u32;
        let mut bpm = self.tempos.first().map_or(120.0, |t| t.bpm);
        for t in &self.tempos {
            if t.tick >= tick {
                break;
            }
            secs += (t.tick - last_tick) as f64 / self.ppq as f64 * 60.0 / bpm;
            last_tick = t.tick;
            bpm = t.bpm;
        }
        secs + (tick - last_tick) as f64 / self.ppq as f64 * 60.0 / bpm
    }

    /// Converts seconds to quarter-note beats using the tempo map.
    pub fn seconds_to_beats(&self, seconds: f64) -> f64 {
        let ppq = self.ppq as f64;
        let mut secs = 0.0;
        let mut beats = 0.0;
        for (i, t) in self.tempos.iter().enumerate() {
            let seg_beats = match self.tempos.get(i + 1) {
                Some(next) => (next.tick - t.tick) as f64 / ppq,
                None => f64::INFINITY,
            };
            let seg_secs = seg_beats * 60.0 / t.bpm;
            if seconds <= secs + seg_secs {
                return beats + (seconds - secs) * t.bpm / 60.0;
            }
            secs += seg_secs;
            beats += seg_beats;
        }
        beats
    }

    /// Tick of the first beat of a 1-based measure number.
    pub fn measure_to_tick(meters: &[(u16, u8, u8)], ppq: u16, measure: u16) -> u32 {
        // meters: (1-based measure, numerator, denominator) sorted by measure.
        let mut tick = 0u32;
        let mut cur_measure = 1u16;
        let mut ticks_per_measure = 4 * ppq as u32;
        for &(m, num, den) in meters {
            if m > measure {
                break;
            }
            tick += (m.saturating_sub(cur_measure)) as u32 * ticks_per_measure;
            cur_measure = m;
            ticks_per_measure = num as u32 * 4 * ppq as u32 / den.max(1) as u32;
        }
        tick + (measure.saturating_sub(cur_measure)) as u32 * ticks_per_measure
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song() -> Song {
        let mut s = Song {
            ppq: 100,
            tempos: vec![
                Tempo {
                    tick: 0,
                    bpm: 120.0,
                },
                Tempo {
                    tick: 400,
                    bpm: 60.0,
                },
            ],
            ..Default::default()
        };
        s.finish();
        s
    }

    #[test]
    fn time_conversions_follow_tempo_map() {
        let s = song();
        // 4 beats at 120 bpm = 2 s, then 1 beat at 60 bpm = 1 s.
        assert_eq!(s.ticks_to_seconds(400), 2.0);
        assert_eq!(s.ticks_to_seconds(500), 3.0);
        assert_eq!(s.seconds_to_beats(3.0), 5.0);
        assert_eq!(s.seconds_to_beats(1.0), 2.0);
    }

    #[test]
    fn measure_to_tick_handles_meter_changes() {
        let meters = [(1, 3, 4), (3, 6, 8)];
        assert_eq!(Song::measure_to_tick(&meters, 100, 1), 0);
        assert_eq!(Song::measure_to_tick(&meters, 100, 3), 600);
        assert_eq!(Song::measure_to_tick(&meters, 100, 4), 900);
    }

    #[test]
    fn finish_adds_defaults_and_dedups() {
        let mut s = Song {
            meters: vec![
                Meter {
                    tick: 0,
                    numerator: 3,
                    denominator: 4,
                },
                Meter {
                    tick: 0,
                    numerator: 4,
                    denominator: 4,
                },
            ],
            ..Default::default()
        };
        s.finish();
        assert_eq!(s.ppq, 120);
        assert_eq!(s.tempos.len(), 1);
        assert_eq!(s.meters.len(), 1);
        assert_eq!(s.meters[0].numerator, 4, "the later entry wins");
    }
}
