//! Resolves WRK audio sources (bundle pool or external WAVEDATA files) and renders regions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::bun::{self, WavFormat};
use crate::model::{AudioRegion, Song};

pub struct Source {
    pub format: WavFormat,
    pub pcm: Vec<u8>,
}

#[derive(Default)]
pub struct Sources {
    by_index: BTreeMap<u32, Source>,
    pub missing: Vec<String>,
}

pub struct Rendered {
    pub format: WavFormat,
    pub pcm: Vec<u8>,
    pub frames: u64,
}

/// File name part of a Windows path like `D:\MUSIC\WAVEDATA\OV12345a.TMP`.
fn base_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

fn find_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let want = name.to_lowercase();
    for dir in dirs {
        let mut stack = vec![dir.clone()];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().to_lowercase() == want)
                {
                    return Some(p);
                }
            }
        }
    }
    None
}

impl Sources {
    pub fn resolve(
        song: &Song,
        bundle: Option<(WavFormat, Vec<u8>)>,
        input: &Path,
        audio_dirs: &[PathBuf],
    ) -> Sources {
        let mut s = Sources::default();
        let mut dirs: Vec<PathBuf> = audio_dirs.to_vec();
        if let Some(parent) = input.parent() {
            dirs.push(parent.to_path_buf());
        }
        let needed: std::collections::BTreeSet<u32> = song
            .audio_regions
            .values()
            .flat_map(|r| r.segments.iter().map(|seg| seg.source))
            .collect();
        for idx in needed {
            let name = song
                .audio_files
                .get(&idx)
                .map(String::as_str)
                .unwrap_or("**");
            if name == "**" {
                match &bundle {
                    Some((f, pcm)) => {
                        // Every "**" source is the bundle's single pool; share it.
                        let src = Source {
                            format: *f,
                            pcm: pcm.clone(),
                        };
                        s.by_index.insert(idx, src);
                    }
                    None => s.missing.push(format!("source {idx} (bundle audio)")),
                }
                continue;
            }
            let base = base_name(name);
            let found = find_in_dirs(base, &dirs);
            let loaded = found
                .as_ref()
                .and_then(|p| std::fs::read(p).ok())
                .and_then(|data| {
                    let b = bun::parse(&data).ok()?;
                    Some(Source {
                        format: b.format,
                        pcm: b.audio.to_vec(),
                    })
                });
            match loaded {
                Some(src) => {
                    s.by_index.insert(idx, src);
                }
                None => s.missing.push(name.to_string()),
            }
        }
        s
    }

    /// Assembles a region's audio, resampled to `target_rate` if given and different.
    pub fn render_at(
        &self,
        region: &AudioRegion,
        target_rate: Option<u32>,
        warnings: &mut Vec<String>,
    ) -> Option<Rendered> {
        let r = self.render(region, warnings)?;
        match target_rate {
            Some(rate) if rate != r.format.sample_rate => match resample(&r, rate) {
                Ok(out) => Some(out),
                Err(e) => {
                    warnings.push(format!("region {:#x}: not resampled ({e:#})", region.id));
                    Some(r)
                }
            },
            _ => Some(r),
        }
    }

    /// Assembles a region's audio. Returns `None` if none of its sources are available.
    pub fn render(&self, region: &AudioRegion, warnings: &mut Vec<String>) -> Option<Rendered> {
        let format = region
            .segments
            .iter()
            .find_map(|seg| self.by_index.get(&seg.source))?
            .format;
        let ba = format.block_align.max(1) as usize;
        let frames = region.length();
        let mut pcm = vec![0u8; frames as usize * ba];
        for seg in &region.segments {
            let Some(src) = self.by_index.get(&seg.source) else {
                warnings.push(format!(
                    "region {:#x}: source {} missing, silence inserted",
                    region.id, seg.source
                ));
                continue;
            };
            if src.format.block_align as usize != ba {
                warnings.push(format!(
                    "region {:#x}: mixed audio formats, segment skipped",
                    region.id
                ));
                continue;
            }
            let from = seg.source_offset as usize * ba;
            let want = seg.length as usize * ba;
            let avail = src.pcm.len().saturating_sub(from).min(want);
            if avail < want {
                warnings.push(format!(
                    "region {:#x}: source {} is {} frames short, padded with silence",
                    region.id,
                    seg.source,
                    (want - avail) / ba
                ));
            }
            let to = seg.region_offset as usize * ba;
            pcm[to..to + avail].copy_from_slice(&src.pcm[from..from + avail]);
        }
        Some(Rendered {
            format,
            pcm,
            frames,
        })
    }
}

/// Resamples 16-bit PCM to `rate` with a band-limited FFT resampler, adding TPDF dither on the
/// way back to 16 bits. The output length is the input length scaled by the rate ratio, with
/// the resampler's delay removed, so clip positions and lengths stay the same.
pub fn resample(r: &Rendered, rate: u32) -> anyhow::Result<Rendered> {
    use rubato::audioadapter_buffers::owned::InterleavedOwned;
    use rubato::{Fft, FixedSync, Resampler};

    if r.format.bits_per_sample != 16 {
        anyhow::bail!("only 16-bit audio can be resampled");
    }
    let channels = r.format.channels.max(1) as usize;
    let frames_in = r.frames as usize;
    let samples: Vec<f32> = r
        .pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b) as f32 / 32768.0)
        .collect();
    let input = InterleavedOwned::new_from(samples, channels, frames_in)
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let mut rs = Fft::<f32>::new(
        r.format.sample_rate as usize,
        rate as usize,
        1024,
        channels,
        FixedSync::Input,
    )?;
    let mut output = InterleavedOwned::new(
        0.0f32,
        channels,
        rs.process_all_needed_output_len(frames_in),
    );
    let (_, produced) = rs.process_all_into_buffer(&input, &mut output, frames_in, None)?;
    let frames_out = ((frames_in as u64 * rate as u64 + r.format.sample_rate as u64 / 2)
        / r.format.sample_rate as u64)
        .min(produced as u64) as usize;
    let data = output.take_data();

    // TPDF dither: the sum of two uniform ±0.5 LSB values, from a small xorshift generator.
    let mut seed = 0x9E37_79B9u32;
    let mut uniform = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as f32 / u32::MAX as f32 - 0.5
    };
    let mut pcm = Vec::with_capacity(frames_out * channels * 2);
    for &s in &data[..frames_out * channels] {
        let v = (s * 32768.0 + uniform() + uniform())
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        pcm.extend_from_slice(&v.to_le_bytes());
    }
    let mut format = r.format;
    format.sample_rate = rate;
    Ok(Rendered {
        format,
        pcm,
        frames: frames_out as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_keeps_pitch_length_and_timing() {
        let (sr_in, sr_out, freq) = (44100u32, 48000u32, 1000.0f64);
        let frames = sr_in as usize; // 1 second
        let amp = 16000.0;
        let pcm: Vec<u8> = (0..frames)
            .flat_map(|i| {
                let v = (amp * (2.0 * std::f64::consts::PI * freq * i as f64 / sr_in as f64).sin())
                    as i16;
                v.to_le_bytes()
            })
            .collect();
        let format = WavFormat {
            format_tag: 1,
            channels: 1,
            sample_rate: sr_in,
            block_align: 2,
            bits_per_sample: 16,
        };
        let out = resample(
            &Rendered {
                format,
                pcm,
                frames: frames as u64,
            },
            sr_out,
        )
        .unwrap();
        assert_eq!(out.format.sample_rate, sr_out);
        assert_eq!(out.frames, sr_out as u64, "length must scale exactly");

        // Compare against an ideal sine at the new rate, away from the edges.
        let got: Vec<f64> = out
            .pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b) as f64)
            .collect();
        let (mut err, mut sig) = (0.0, 0.0);
        for (i, g) in got
            .iter()
            .enumerate()
            .take(sr_out as usize - 2000)
            .skip(2000)
        {
            let ideal = amp * (2.0 * std::f64::consts::PI * freq * i as f64 / sr_out as f64).sin();
            err += (g - ideal).powi(2);
            sig += ideal.powi(2);
        }
        let snr_db = 10.0 * (sig / err).log10();
        assert!(
            snr_db > 70.0,
            "resampled sine deviates from ideal: SNR {snr_db:.1} dB"
        );
    }
}
