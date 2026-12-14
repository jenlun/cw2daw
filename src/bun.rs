//! Reader for Cakewalk `.bun` bundle files.
//!
//! A bundle is a RIFF/WAVE file whose single `data` chunk holds all recorded audio back to
//! back. After the RIFF (outside its declared size) a top-level `wrk4` chunk carries a complete
//! WRK project; its audio table addresses the bundle audio by sample offset.

use std::ops::Range;

use anyhow::{Result, bail};

#[derive(Debug, Clone, Copy)]
pub struct WavFormat {
    pub format_tag: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub block_align: u16,
    pub bits_per_sample: u16,
}

pub struct Bundle<'a> {
    pub format: WavFormat,
    /// Raw PCM frames of the bundle's audio pool.
    pub audio: &'a [u8],
    /// Embedded WRK project, if present.
    pub project: Option<&'a [u8]>,
}

pub fn is_bundle(data: &[u8]) -> bool {
    data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE"
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

/// Walks chunks in `data[range]`, returning (id, payload range). Sizes are clamped to the data.
fn walk(data: &[u8], range: Range<usize>) -> Vec<(String, Range<usize>)> {
    let mut out = Vec::new();
    let mut off = range.start;
    while off + 8 <= range.end {
        let id = &data[off..off + 4];
        if !id.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
            break;
        }
        let size = le32(data, off + 4) as usize;
        let start = off + 8;
        let end = start.saturating_add(size).min(data.len());
        out.push((String::from_utf8_lossy(id).into_owned(), start..end));
        off = end + (size & 1);
    }
    out
}

pub fn parse(data: &[u8]) -> Result<Bundle<'_>> {
    if !is_bundle(data) {
        bail!("not a RIFF/WAVE bundle");
    }
    let riff_end = (8 + le32(data, 4) as usize).min(data.len());
    let mut chunks = walk(data, 12..riff_end);
    chunks.extend(walk(data, riff_end + (riff_end & 1)..data.len()));

    let mut format = None;
    let mut audio = None;
    let mut project = None;
    for (id, r) in &chunks {
        match id.as_str() {
            "fmt " if r.len() >= 16 => {
                let f = &data[r.clone()];
                format = Some(WavFormat {
                    format_tag: le16(f, 0),
                    channels: le16(f, 2),
                    sample_rate: le32(f, 4),
                    block_align: le16(f, 12),
                    bits_per_sample: le16(f, 14),
                });
            }
            "data" if audio.is_none() => audio = Some(&data[r.clone()]),
            "wrk4" => project = Some(&data[r.clone()]),
            _ => {}
        }
    }
    let Some(format) = format else {
        bail!("bundle has no fmt chunk")
    };
    if format.format_tag != 1 {
        bail!(
            "unsupported audio format tag {} (only PCM is supported)",
            format.format_tag
        );
    }
    Ok(Bundle {
        format,
        audio: audio.unwrap_or(&[]),
        project,
    })
}

/// Builds a PCM WAV file in memory.
pub fn wav_bytes(format: &WavFormat, pcm: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(44 + pcm.len());
    let byte_rate = format.sample_rate * format.block_align as u32;
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + pcm.len() as u32 + (pcm.len() as u32 & 1)).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&format.channels.to_le_bytes());
    out.extend_from_slice(&format.sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&format.block_align.to_le_bytes());
    out.extend_from_slice(&format.bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(pcm);
    if pcm.len() & 1 == 1 {
        out.push(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::bundle;

    #[test]
    fn finds_audio_and_project_after_riff() {
        let pcm: Vec<u8> = (0..20u8).collect();
        let file = bundle(&pcm, Some(b"CAKEWALK\x1a\x00\x03\xff"));
        let b = parse(&file).unwrap();
        assert_eq!(
            (
                b.format.channels,
                b.format.sample_rate,
                b.format.bits_per_sample
            ),
            (1, 44100, 16)
        );
        assert_eq!(b.audio, &pcm[..]);
        assert!(b.project.unwrap().starts_with(b"CAKEWALK"));
    }

    #[test]
    fn bundle_without_project() {
        let file = bundle(&[0; 4], None);
        let b = parse(&file).unwrap();
        assert!(b.project.is_none());
    }

    #[test]
    fn wav_roundtrip() {
        let pcm = [1u8, 2, 3, 4, 5, 6];
        let file = bundle(&pcm, None);
        let b = parse(&file).unwrap();
        let wav = wav_bytes(&b.format, b.audio);
        let again = parse(&wav).unwrap();
        assert_eq!(again.audio, &pcm[..]);
        assert_eq!(again.format.sample_rate, 44100);
    }
}
