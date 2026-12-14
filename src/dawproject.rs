//! DAWproject (https://github.com/bitwig/dawproject) writer.
//!
//! MIDI tracks become note tracks (notes + controller automation inside each clip; instrument
//! choice is left to the user, with the original GM program noted in the track comment).
//! Audio tracks get one WAV per Cakewalk audio region, placed by beat time with warp markers
//! so playback stays sample-exact across tempo changes.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;

use anyhow::Result;
use zip::write::SimpleFileOptions;

use crate::audio::Sources;
use crate::bun::wav_bytes;
use crate::gm;
use crate::model::*;
use crate::smf::{clamp7, track_name};

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\n' => o.push_str("&#10;"),
            c if (c as u32) < 0x20 && c != '\t' => {}
            c => o.push(c),
        }
    }
    o
}

/// Compact decimal formatting for times and values.
fn num(v: f64) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".into()
    } else {
        s.into()
    }
}

struct Ids(u32);
impl Ids {
    fn next(&mut self) -> String {
        self.0 += 1;
        format!("id{}", self.0)
    }
}

fn sanitize(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() { "audio".into() } else { s }
}

/// MIDI channels (0-based) a track's events actually play on, after the track's forced channel.
fn effective_channels(t: &Track) -> std::collections::BTreeSet<u8> {
    let mut set = std::collections::BTreeSet::new();
    for e in t.midi_clips.iter().flat_map(|c| &c.events) {
        let ch = match e.kind {
            MidiKind::Note { channel, .. }
            | MidiKind::Controller { channel, .. }
            | MidiKind::Program { channel, .. }
            | MidiKind::PitchBend { channel, .. }
            | MidiKind::ChannelPressure { channel, .. }
            | MidiKind::PolyPressure { channel, .. } => channel,
            MidiKind::Sysex(_) | MidiKind::Text { .. } => continue,
        };
        set.insert(t.channel.unwrap_or(ch) & 0x0F);
    }
    if set.is_empty() {
        set.extend(t.channel);
    }
    set
}

/// Track name as shown in the DAW: MIDI tracks get their channel(s) appended, since
/// DAWproject has no way to set a track's MIDI output channel.
fn display_name(t: &Track, with_channel: bool) -> String {
    let name = track_name(t);
    if t.is_audio || !with_channel {
        return name;
    }
    let chans: Vec<String> = effective_channels(t)
        .iter()
        .map(|c| (c + 1).to_string())
        .collect();
    if chans.is_empty() {
        name
    } else {
        format!("{name} [ch {}]", chans.join(","))
    }
}

fn track_comment(t: &Track) -> String {
    if t.is_audio {
        return "Cakewalk audio track".into();
    }
    let mut parts = Vec::new();
    if let Some(p) = t.patch {
        parts.push(format!(
            "GM program {} ({})",
            p as u32 + 1,
            gm::PROGRAMS[p as usize & 127]
        ));
    }
    if let Some(b) = t.bank {
        parts.push(format!("bank {} (MSB {}, LSB {})", b, b >> 7, b & 0x7F));
    }
    let chans = effective_channels(t);
    if !chans.is_empty() {
        let list: Vec<String> = chans.iter().map(|c| (c + 1).to_string()).collect();
        let label = if chans.len() == 1 {
            "MIDI channel"
        } else {
            "MIDI channels"
        };
        parts.push(format!("{label} {}", list.join(", ")));
        if chans.contains(&9) {
            parts.push("drums on 10".into());
        }
    }
    if t.channel.is_none() {
        parts.push("channel not forced by track".into());
    }
    parts.push(format!("port {}", t.port as u32 + 1));
    if let Some(v) = t.volume {
        parts.push(format!("volume {v}"));
    }
    if let Some(p) = t.pan {
        parts.push(format!("pan {p}"));
    }
    if t.key_offset != 0 {
        parts.push(format!("transpose {:+} (applied)", t.key_offset));
    }
    parts.join(", ")
}

pub struct Output {
    pub bytes: Vec<u8>,
    pub audio_files: usize,
    pub warnings: Vec<String>,
}

pub struct Options {
    /// Resample all audio to this rate (e.g. 48000 for a default Cubase project).
    pub sample_rate: Option<u32>,
    /// Append " [ch N]" to MIDI track names.
    pub channel_in_name: bool,
}

pub fn write(
    song: &Song,
    sources: &Sources,
    title_fallback: &str,
    opts: &Options,
) -> Result<Output> {
    let sample_rate = opts.sample_rate;
    let mut ids = Ids(0);
    let mut warnings = Vec::new();
    let ppq = song.ppq as u32;
    let beats = |tick: u32| song.ticks_to_beats(tick);

    // Render audio regions referenced by clips.
    let mut audio_files: BTreeMap<u32, (String, crate::audio::Rendered)> = BTreeMap::new();
    for t in &song.tracks {
        for c in &t.audio_clips {
            if audio_files.contains_key(&c.region) {
                continue;
            }
            let Some(region) = song.audio_regions.get(&c.region) else {
                warnings.push(format!(
                    "audio clip {:?} refers to unknown region {:#x}",
                    c.name, c.region
                ));
                continue;
            };
            if let Some(r) = sources.render_at(region, sample_rate, &mut warnings) {
                let path = format!("audio/{}-{:x}.wav", sanitize(&c.name), c.region);
                audio_files.insert(c.region, (path, r));
            }
        }
    }

    let tracks: Vec<&Track> = song
        .tracks
        .iter()
        .filter(|t| !t.midi_clips.is_empty() || !t.audio_clips.is_empty())
        .collect();

    let mut x = String::new();
    let tempo_id = ids.next();
    let ts_id = ids.next();
    let master_track_id = ids.next();
    let master_id = ids.next();
    let _ = writeln!(
        x,
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#
    );
    let _ = writeln!(x, r#"<Project version="1.0">"#);
    let _ = writeln!(
        x,
        r#"  <Application name="cw2daw" version="{}"/>"#,
        env!("CARGO_PKG_VERSION")
    );
    let _ = writeln!(x, "  <Transport>");
    let _ = writeln!(
        x,
        r#"    <Tempo id="{tempo_id}" name="Tempo" unit="bpm" min="20" max="999" value="{}"/>"#,
        num(song.tempos[0].bpm)
    );
    let m0 = song.meters[0];
    let _ = writeln!(
        x,
        r#"    <TimeSignature id="{ts_id}" numerator="{}" denominator="{}"/>"#,
        m0.numerator, m0.denominator
    );
    let _ = writeln!(x, "  </Transport>");

    // Structure.
    let _ = writeln!(x, "  <Structure>");
    let mut track_ids = Vec::new();
    for t in &tracks {
        let tid = ids.next();
        let cid = ids.next();
        let content = if t.is_audio { "audio" } else { "notes" };
        let pan = if t.is_audio {
            t.pan.map_or(0.5, |p| p as f64 / 127.0)
        } else {
            0.5
        };
        let _ = writeln!(
            x,
            r#"    <Track id="{tid}" name="{}" comment="{}" contentType="{content}" loaded="true">"#,
            esc(&display_name(t, opts.channel_in_name)),
            esc(&track_comment(t))
        );
        let _ = writeln!(
            x,
            r#"      <Channel id="{cid}" role="regular" audioChannels="2" destination="{master_id}" solo="false">"#
        );
        let _ = writeln!(
            x,
            r#"        <Mute id="{}" name="Mute" value="{}"/>"#,
            ids.next(),
            t.muted
        );
        let _ = writeln!(
            x,
            r#"        <Pan id="{}" name="Pan" unit="normalized" min="0" max="1" value="{}"/>"#,
            ids.next(),
            num(pan)
        );
        let _ = writeln!(
            x,
            r#"        <Volume id="{}" name="Volume" unit="linear" min="0" max="2" value="1"/>"#,
            ids.next()
        );
        let _ = writeln!(x, "      </Channel>");
        let _ = writeln!(x, "    </Track>");
        track_ids.push(tid);
    }
    let _ = writeln!(
        x,
        r#"    <Track id="{master_track_id}" name="Master" contentType="audio notes" loaded="true">"#
    );
    let _ = writeln!(
        x,
        r#"      <Channel id="{master_id}" role="master" audioChannels="2" solo="false">"#
    );
    let _ = writeln!(
        x,
        r#"        <Mute id="{}" name="Mute" value="false"/>"#,
        ids.next()
    );
    let _ = writeln!(
        x,
        r#"        <Pan id="{}" name="Pan" unit="normalized" min="0" max="1" value="0.5"/>"#,
        ids.next()
    );
    let _ = writeln!(
        x,
        r#"        <Volume id="{}" name="Volume" unit="linear" min="0" max="2" value="1"/>"#,
        ids.next()
    );
    let _ = writeln!(x, "      </Channel>");
    let _ = writeln!(x, "    </Track>");
    let _ = writeln!(x, "  </Structure>");

    // Arrangement.
    let _ = writeln!(x, r#"  <Arrangement id="{}">"#, ids.next());
    let _ = writeln!(x, r#"    <Lanes id="{}" timeUnit="beats">"#, ids.next());
    for (t, tid) in tracks.iter().zip(&track_ids) {
        let _ = writeln!(x, r#"      <Lanes id="{}" track="{tid}">"#, ids.next());
        let _ = writeln!(x, r#"        <Clips id="{}">"#, ids.next());
        for clip in &t.midi_clips {
            write_midi_clip(&mut x, &mut ids, song, t, clip, ppq);
        }
        for c in &t.audio_clips {
            let Some((path, r)) = audio_files.get(&c.region) else {
                continue;
            };
            let sr = r.format.sample_rate as f64;
            let dur_s = r.frames as f64 / sr;
            let start_s = song.ticks_to_seconds(c.tick);
            let start_b = beats(c.tick);
            let end_b = song.seconds_to_beats(start_s + dur_s);
            let _ = writeln!(
                x,
                r#"          <Clip name="{}" time="{}" duration="{}" playStart="0" contentTimeUnit="beats" fadeTimeUnit="beats" fadeInTime="0" fadeOutTime="0">"#,
                esc(&c.name),
                num(start_b),
                num(end_b - start_b)
            );
            let _ = writeln!(
                x,
                r#"            <Warps id="{}" timeUnit="beats" contentTimeUnit="seconds">"#,
                ids.next()
            );
            let _ = writeln!(
                x,
                r#"              <Audio id="{}" channels="{}" sampleRate="{}" duration="{}">"#,
                ids.next(),
                r.format.channels,
                r.format.sample_rate,
                num(dur_s)
            );
            let _ = writeln!(x, r#"                <File path="{}"/>"#, esc(path));
            let _ = writeln!(x, "              </Audio>");
            // Warp points at the start, at each tempo change inside the clip, and at the end.
            let mut warps = vec![(0.0, 0.0)];
            for tc in &song.tempos {
                let b = beats(tc.tick);
                if b > start_b && b < end_b {
                    warps.push((b - start_b, song.ticks_to_seconds(tc.tick) - start_s));
                }
            }
            warps.push((end_b - start_b, dur_s));
            for (tb, cs) in warps {
                let _ = writeln!(
                    x,
                    r#"              <Warp time="{}" contentTime="{}"/>"#,
                    num(tb),
                    num(cs)
                );
            }
            let _ = writeln!(x, "            </Warps>");
            let _ = writeln!(x, "          </Clip>");
        }
        let _ = writeln!(x, "        </Clips>");
        let _ = writeln!(x, "      </Lanes>");
    }
    let _ = writeln!(x, "    </Lanes>");
    let _ = writeln!(x, r#"    <TempoAutomation id="{}" unit="bpm">"#, ids.next());
    let _ = writeln!(x, r#"      <Target parameter="{tempo_id}"/>"#);
    for t in &song.tempos {
        let _ = writeln!(
            x,
            r#"      <RealPoint time="{}" value="{}" interpolation="hold"/>"#,
            num(beats(t.tick)),
            num(t.bpm)
        );
    }
    let _ = writeln!(x, "    </TempoAutomation>");
    let _ = writeln!(x, r#"    <TimeSignatureAutomation id="{}">"#, ids.next());
    let _ = writeln!(x, r#"      <Target parameter="{ts_id}"/>"#);
    for m in &song.meters {
        let _ = writeln!(
            x,
            r#"      <TimeSignaturePoint time="{}" numerator="{}" denominator="{}"/>"#,
            num(beats(m.tick)),
            m.numerator,
            m.denominator
        );
    }
    let _ = writeln!(x, "    </TimeSignatureAutomation>");
    let _ = writeln!(x, "  </Arrangement>");
    let _ = writeln!(x, "</Project>");

    // Metadata.
    let mut md = String::new();
    let _ = writeln!(
        md,
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#
    );
    let _ = writeln!(md, "<MetaData>");
    let title = song
        .title
        .clone()
        .unwrap_or_else(|| title_fallback.to_string());
    let _ = writeln!(md, "  <Title>{}</Title>", esc(&title));
    if let Some(a) = &song.author {
        let _ = writeln!(md, "  <Artist>{}</Artist>", esc(a));
    }
    if let Some(c) = &song.copyright {
        let _ = writeln!(md, "  <Copyright>{}</Copyright>", esc(c));
    }
    let _ = writeln!(
        md,
        "  <Comment>{}</Comment>",
        esc(&format!(
            "Converted from Cakewalk by cw2daw{}",
            song.comments
                .as_deref()
                .map(|c| format!("\n\n{c}"))
                .unwrap_or_default()
        ))
    );
    let _ = writeln!(md, "</MetaData>");

    // Zip.
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let deflate = SimpleFileOptions::default();
    let stored = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .large_file(true);
    zip.start_file("project.xml", deflate)?;
    zip.write_all(x.as_bytes())?;
    zip.start_file("metadata.xml", deflate)?;
    zip.write_all(md.as_bytes())?;
    for (path, r) in audio_files.values() {
        zip.start_file(path.as_str(), stored)?;
        zip.write_all(&wav_bytes(&r.format, &r.pcm))?;
    }
    let bytes = zip.finish()?.into_inner();
    Ok(Output {
        bytes,
        audio_files: audio_files.len(),
        warnings,
    })
}

fn write_midi_clip(
    x: &mut String,
    ids: &mut Ids,
    song: &Song,
    t: &Track,
    clip: &MidiClip,
    ppq: u32,
) {
    let first = clip.events[0].tick;
    let last_end = clip
        .events
        .iter()
        .map(|e| match e.kind {
            MidiKind::Note { duration, .. } => e.tick + duration,
            _ => e.tick,
        })
        .max()
        .unwrap_or(first);
    let start = first - first % ppq;
    let end = last_end.div_ceil(ppq).max(start / ppq + 1) * ppq;
    let rel = |tick: u32| song.ticks_to_beats(tick - start);
    let chan_of = |c: u8| t.channel.unwrap_or(c) & 0x0F;

    let notes: Vec<_> = clip
        .events
        .iter()
        .filter_map(|e| match e.kind {
            MidiKind::Note {
                channel,
                key,
                velocity,
                duration,
            } => Some((e.tick, channel, key, velocity, duration)),
            _ => None,
        })
        .collect();
    // Controller lanes keyed by (channel, controller).
    let mut ccs: BTreeMap<(u8, u8), Vec<(u32, u8)>> = BTreeMap::new();
    for e in &clip.events {
        if let MidiKind::Controller {
            channel,
            controller,
            value,
        } = e.kind
        {
            ccs.entry((chan_of(channel), controller))
                .or_default()
                .push((e.tick, value));
        }
    }

    let name = if clip.name.is_empty() {
        String::new()
    } else {
        format!(r#" name="{}""#, esc(&clip.name))
    };
    let _ = writeln!(
        x,
        r#"          <Clip{name} time="{}" duration="{}" playStart="0">"#,
        num(song.ticks_to_beats(start)),
        num(song.ticks_to_beats(end - start))
    );
    let wrap = !ccs.is_empty();
    let ind = if wrap {
        "              "
    } else {
        "            "
    };
    if wrap {
        let _ = writeln!(x, r#"            <Lanes id="{}">"#, ids.next());
    }
    let _ = writeln!(x, r#"{ind}<Notes id="{}">"#, ids.next());
    for (tick, channel, key, vel, dur) in notes {
        let k = clamp7(key as i32 + t.key_offset as i32);
        let v = clamp7(vel as i32 + t.vel_offset as i32).max(1);
        let _ = writeln!(
            x,
            r#"{ind}  <Note time="{}" duration="{}" channel="{}" key="{k}" vel="{}" rel="{}"/>"#,
            num(rel(tick)),
            num(song.ticks_to_beats(dur.max(1))),
            chan_of(channel),
            num(v as f64 / 127.0),
            num(v as f64 / 127.0)
        );
    }
    let _ = writeln!(x, "{ind}</Notes>");
    for ((ch, cc), pts) in &ccs {
        let _ = writeln!(x, r#"{ind}<Points id="{}" unit="normalized">"#, ids.next());
        let _ = writeln!(
            x,
            r#"{ind}  <Target expression="channelController" channel="{ch}" controller="{cc}"/>"#
        );
        for (tick, v) in pts {
            let _ = writeln!(
                x,
                r#"{ind}  <RealPoint time="{}" value="{}" interpolation="hold"/>"#,
                num(rel(*tick)),
                num(*v as f64 / 127.0)
            );
        }
        let _ = writeln!(x, "{ind}</Points>");
    }
    if wrap {
        let _ = writeln!(x, "            </Lanes>");
    }
    let _ = writeln!(x, "          </Clip>");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Sources;
    use crate::testutil::{P, WrkBuilder, bundle, ntrack};
    use std::io::Read;

    /// A bundle with one MIDI track and one audio clip, converted end to end.
    fn convert() -> (String, zip::ZipArchive<std::io::Cursor<Vec<u8>>>) {
        let stream = P::default()
            .u16(0)
            .str8("Take 1")
            .u32(1)
            .u24(120)
            .u8(0x99)
            .u8(36)
            .u8(100)
            .u16(60)
            .0;
        let audio = P::default()
            .u16(1)
            .str8("")
            .u32(1)
            .u24(240)
            .u8(4)
            .u32(44100)
            .u32(0)
            .str32("Take2/0")
            .bytes(&[0, 0x40, 0, 0])
            .u32(7)
            .0;
        let aud1 = P::default()
            .bytes(b"aud1")
            .u32(0)
            .u32(1)
            .u32(7)
            .u32(1)
            .u32(1)
            .u32(0)
            .u32(0)
            .u32(4410)
            .bytes(b"fref")
            .u32(1)
            .str32("**")
            .u32(0)
            .0;
        let project = WrkBuilder::new(3)
            .chunk(10, &P::default().u16(120).0)
            .chunk(33, &aud1)
            .chunk(36, &ntrack(0, "Drums & <Perc>", -1, 0, 9))
            .chunk(45, &stream)
            .chunk(36, &ntrack(1, "Vocal", -1, 0xFF, 0))
            .chunk(45, &audio)
            .build();
        let file = bundle(&vec![1u8; 44100 * 2], Some(&project));
        let path = std::path::Path::new("test.bun");
        let b = crate::bun::parse(&file).unwrap();
        let song = crate::wrk::parse(b.project.unwrap()).unwrap();
        let sources = Sources::resolve(&song, Some((b.format, b.audio.to_vec())), path, &[]);
        let opts = Options {
            sample_rate: None,
            channel_in_name: true,
        };
        let out = write(&song, &sources, "test", &opts).unwrap();
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(out.bytes)).unwrap();
        let mut xml = String::new();
        zip.by_name("project.xml")
            .unwrap()
            .read_to_string(&mut xml)
            .unwrap();
        (xml, zip)
    }

    #[test]
    fn writes_tracks_clips_and_audio() {
        let (xml, mut zip) = convert();
        assert!(
            xml.contains(r#"name="Drums &amp; &lt;Perc&gt; [ch 10]""#),
            "escaped name with channel"
        );
        assert!(xml.contains(r#"<Note time="0" duration="0.5" channel="9" key="36""#));
        assert!(
            xml.contains(r#"<Clip name="Take2/0" time="2" duration="0.2""#),
            "{xml}"
        );
        assert!(xml.contains(r#"<Warp time="0.2" contentTime="0.1"/>"#));
        let wav = zip.by_name("audio/Take2_0-7.wav").unwrap();
        assert_eq!(wav.size(), 44 + 4410 * 2);
    }

    /// Validates against the official schema when xmllint is installed (CI installs it).
    #[test]
    fn project_xml_matches_schema() {
        let (xml, _) = convert();
        let dir = std::env::temp_dir().join(format!("cw2daw-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("project.xml");
        std::fs::write(&file, xml).unwrap();
        let schema = concat!(env!("CARGO_MANIFEST_DIR"), "/schema/Project.xsd");
        let res = std::process::Command::new("xmllint")
            .args(["--noout", "--schema", schema])
            .arg(&file)
            .output();
        std::fs::remove_dir_all(&dir).ok();
        match res {
            Ok(out) => assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            ),
            Err(_) => eprintln!("xmllint not found; schema check skipped"),
        }
    }
}
