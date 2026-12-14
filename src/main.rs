//! cw2daw: converts old Cakewalk projects (`.wrk`) and bundles (`.bun`) to DAWproject and
//! Standard MIDI Files.
//!
//! Readers (`wrk`, `bun`) produce a format-neutral [`model::Song`]; writers (`dawproject`, `smf`)
//! consume it. See `README.md` for usage and `docs/FORMAT.md` for the file formats.

mod audio;
mod bun;
mod bytes;
mod dawproject;
mod gm;
mod model;
mod smf;
#[cfg(test)]
mod testutil;
mod wrk;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use model::{MidiKind, Song};

#[derive(Parser)]
#[command(
    version,
    about = "Convert old Cakewalk projects (.wrk, .bun) to DAWproject and Standard MIDI Files"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Convert files or directories (searched recursively) of .wrk/.bun files.
    Convert {
        /// Input files or directories.
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        /// Output directory; the input folder structure is mirrored inside it.
        #[arg(short, long, default_value = "converted")]
        output: PathBuf,
        /// Extra folders to search for external audio (Cakewalk WAVEDATA files).
        #[arg(long = "audio-dir")]
        audio_dirs: Vec<PathBuf>,
        /// Skip the .dawproject output.
        #[arg(long)]
        no_dawproject: bool,
        /// Skip the .mid output.
        #[arg(long)]
        no_midi: bool,
        /// Resample all audio to this rate, e.g. 48000. The recordings are 44100 Hz, and
        /// DAWproject cannot tell a DAW the project rate: Cubase keeps its default 48 kHz and
        /// plays unconverted audio pitched up.
        #[arg(long, value_parser = clap::value_parser!(u32).range(8000..=384000))]
        sample_rate: Option<u32>,
        /// Don't append the MIDI channel ("[ch 10]") to MIDI track names in the .dawproject.
        #[arg(long)]
        no_channel_in_name: bool,
    },
    /// Print what the reader finds in one or more files.
    Inspect {
        files: Vec<PathBuf>,
        /// Also list raw WRK chunks.
        #[arg(long)]
        chunks: bool,
        /// One summary line per file.
        #[arg(long)]
        brief: bool,
    },
}

/// A loaded input: the song plus, for bundles, the audio pool it refers to.
pub struct Loaded {
    pub song: Song,
    pub bundle_audio: Option<(bun::WavFormat, Vec<u8>)>,
    pub wrk_bytes: Option<Vec<u8>>,
}

pub fn load(path: &Path) -> Result<Loaded> {
    let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    if data.starts_with(wrk::MAGIC) {
        let song = wrk::parse(&data)?;
        return Ok(Loaded {
            song,
            bundle_audio: None,
            wrk_bytes: Some(data),
        });
    }
    if bun::is_bundle(&data) {
        let b = bun::parse(&data)?;
        let audio = Some((b.format, b.audio.to_vec()));
        let Some(project) = b.project else {
            let mut song = Song::default();
            song.warnings
                .push("bundle has no embedded project; exporting audio only".into());
            song.finish();
            return Ok(Loaded {
                song,
                bundle_audio: audio,
                wrk_bytes: None,
            });
        };
        let song = wrk::parse(project).context("embedded project")?;
        return Ok(Loaded {
            song,
            bundle_audio: audio,
            wrk_bytes: Some(project.to_vec()),
        });
    }
    bail!("unrecognised file type")
}

fn inspect(path: &Path, chunks: bool, brief: bool) -> Result<()> {
    let l = load(path)?;
    let s = &l.song;
    let notes: usize = s
        .tracks
        .iter()
        .flat_map(|t| &t.midi_clips)
        .flat_map(|c| &c.events)
        .filter(|e| matches!(e.kind, MidiKind::Note { .. }))
        .count();
    let audio_clips: usize = s.tracks.iter().map(|t| t.audio_clips.len()).sum();
    if brief {
        println!(
            "{}: ppq={} tempo={:.2} tracks={} notes={} audio_clips={} regions={} files={} warnings={}",
            path.display(),
            s.ppq,
            s.tempos[0].bpm,
            s.tracks.len(),
            notes,
            audio_clips,
            s.audio_regions.len(),
            s.audio_files.len(),
            s.warnings.len()
        );
        for w in &s.warnings {
            println!("    warning: {w}");
        }
        return Ok(());
    }
    println!("== {}", path.display());
    if let Some((f, pcm)) = &l.bundle_audio {
        let frames = pcm.len() / f.block_align.max(1) as usize;
        println!(
            "bundle audio: {} ch, {} Hz, {} bit, {} frames ({:.1} s)",
            f.channels,
            f.sample_rate,
            f.bits_per_sample,
            frames,
            frames as f64 / f.sample_rate as f64
        );
    }
    if let (true, Some(bytes)) = (chunks, &l.wrk_bytes) {
        let (h, cs) = wrk::read_chunks(bytes)?;
        println!("WRK version {}.{}", h.major, h.minor);
        for c in cs {
            let head: String = c.data.iter().take(24).map(|b| format!("{b:02x}")).collect();
            println!(
                "  {:#08x} id={:3} len={:6} {head}",
                c.offset,
                c.id,
                c.data.len()
            );
        }
    }
    println!(
        "title={:?} author={:?} copyright={:?}",
        s.title, s.author, s.copyright
    );
    println!("ppq={}", s.ppq);
    for t in &s.tempos {
        println!("tempo @{}: {:.2} bpm", t.tick, t.bpm);
    }
    for m in &s.meters {
        println!("meter @{}: {}/{}", m.tick, m.numerator, m.denominator);
    }
    for t in &s.tracks {
        let n: usize = t.midi_clips.iter().map(|c| c.events.len()).sum();
        println!(
            "track {:2} {:20} {} ch={:?} port={} bank={:?} patch={:?} vol={:?} pan={:?} key={} vel={} muted={} clips={} events={} audio={}",
            t.number,
            format!("{:?}", t.name),
            if t.is_audio { "AUDIO" } else { "midi " },
            t.channel,
            t.port,
            t.bank,
            t.patch,
            t.volume,
            t.pan,
            t.key_offset,
            t.vel_offset,
            t.muted,
            t.midi_clips.len(),
            n,
            t.audio_clips.len()
        );
        for a in &t.audio_clips {
            let len = s.audio_regions.get(&a.region).map(|r| r.length());
            println!(
                "      audio clip {:?} tick={} sample={} ({:.3} s, tempo map says {:.3} s) region={:#x} len={:?}",
                a.name,
                a.tick,
                a.sample_pos,
                a.sample_pos as f64 / 44100.0,
                s.ticks_to_seconds(a.tick),
                a.region,
                len
            );
        }
    }
    for r in s.audio_regions.values() {
        println!("region {:#x}: {:?}", r.id, r.segments);
    }
    for (i, f) in &s.audio_files {
        println!("audio file {i}: {f:?}");
    }
    for w in &s.warnings {
        println!("warning: {w}");
    }
    Ok(())
}

fn is_input(p: &Path) -> bool {
    p.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .is_some_and(|e| e == "wrk" || e == "bun")
}

/// Expands inputs to (file, path relative to the output root) pairs. A directory's contents
/// map directly into the output root (`songs/a/b.wrk` → `<output>/a/b.*`).
fn collect_inputs(inputs: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    let mut out = Vec::new();
    for input in inputs {
        if input.is_dir() {
            let root = input.as_path();
            let mut stack = vec![input.clone()];
            while let Some(d) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&d) else {
                    continue;
                };
                let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
                entries.sort();
                for p in entries {
                    if p.is_dir() {
                        stack.push(p);
                    } else if is_input(&p) {
                        let rel = p.strip_prefix(root).unwrap_or(&p).to_path_buf();
                        out.push((p, rel));
                    }
                }
            }
        } else {
            let name = input.file_name().map(PathBuf::from).unwrap_or_default();
            out.push((input.clone(), name));
        }
    }
    out
}

struct ConvertOpts<'a> {
    output: &'a Path,
    audio_dirs: &'a [PathBuf],
    dawproject: bool,
    midi: bool,
    sample_rate: Option<u32>,
    channel_in_name: bool,
}

fn convert_one(
    input: &Path,
    rel: &Path,
    opts: &ConvertOpts,
    used: &mut HashSet<PathBuf>,
) -> Result<Vec<String>> {
    let loaded = load(input)?;
    let mut song = loaded.song;
    let stem = rel
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let ext = rel
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let dir = opts.output.join(rel.parent().unwrap_or(Path::new("")));
    std::fs::create_dir_all(&dir)?;
    // Same-named .wrk and .bun in one folder would collide; disambiguate the second one.
    let mut base = dir.join(&stem);
    if !used.insert(base.clone()) {
        base = dir.join(format!("{stem} ({ext})"));
        used.insert(base.clone());
    }
    let mut report = Vec::new();
    let with_ext = |e: &str| {
        let mut p = base.clone().into_os_string();
        p.push(e);
        PathBuf::from(p)
    };

    if loaded.wrk_bytes.is_none() {
        // Bundle without project: save the audio pool as a plain WAV.
        if let Some((f, pcm)) = loaded.bundle_audio {
            let frames = (pcm.len() / f.block_align.max(1) as usize) as u64;
            let mut r = audio::Rendered {
                format: f,
                pcm,
                frames,
            };
            if let Some(rate) = opts.sample_rate.filter(|&rate| rate != f.sample_rate) {
                r = audio::resample(&r, rate)?;
            }
            let p = with_ext(".wav");
            std::fs::write(&p, bun::wav_bytes(&r.format, &r.pcm))?;
            report.push(format!(
                "-> {} (no project inside; audio only)",
                p.display()
            ));
        }
        return Ok(report);
    }

    if opts.midi {
        let p = with_ext(".mid");
        std::fs::write(&p, smf::write(&song))?;
        report.push(format!("-> {}", p.display()));
    }
    if opts.dawproject {
        let sources = audio::Sources::resolve(&song, loaded.bundle_audio, input, opts.audio_dirs);
        if !sources.missing.is_empty() {
            song.warnings.push(format!(
                "{} external audio file(s) not found, their clips are left out: {}",
                sources.missing.len(),
                sources.missing.join(", ")
            ));
        }
        let dp_opts = dawproject::Options {
            sample_rate: opts.sample_rate,
            channel_in_name: opts.channel_in_name,
        };
        let out = dawproject::write(&song, &sources, &stem, &dp_opts)?;
        song.warnings.extend(out.warnings);
        let p = with_ext(".dawproject");
        std::fs::write(&p, out.bytes)?;
        report.push(format!(
            "-> {} ({} audio file(s))",
            p.display(),
            out.audio_files
        ));
    }
    report.extend(song.warnings.iter().map(|w| format!("warning: {w}")));
    Ok(report)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Convert {
            inputs,
            output,
            audio_dirs,
            no_dawproject,
            no_midi,
            sample_rate,
            no_channel_in_name,
        } => {
            let opts = ConvertOpts {
                output: &output,
                audio_dirs: &audio_dirs,
                dawproject: !no_dawproject,
                midi: !no_midi,
                sample_rate,
                channel_in_name: !no_channel_in_name,
            };
            let mut used = HashSet::new();
            let (mut ok, mut failed) = (0, 0);
            for (file, rel) in collect_inputs(&inputs) {
                println!("{}", file.display());
                match convert_one(&file, &rel, &opts, &mut used) {
                    Ok(lines) => {
                        ok += 1;
                        for l in lines {
                            println!("  {l}");
                        }
                    }
                    Err(e) => {
                        failed += 1;
                        println!("  ERROR: {e:#}");
                    }
                }
            }
            println!("\n{ok} converted, {failed} failed");
            if failed > 0 {
                std::process::exit(1);
            }
        }
        Command::Inspect {
            files,
            chunks,
            brief,
        } => {
            for f in files {
                if let Err(e) = inspect(&f, chunks, brief) {
                    println!("{}: ERROR {e:#}", f.display());
                }
            }
        }
    }
    Ok(())
}
