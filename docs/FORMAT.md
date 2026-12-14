# Cakewalk file formats

This is what cw2daw knows about Cakewalk's `.wrk` project and `.bun` bundle files. Steinberg,
Cakewalk and BandLab publish no specification. The basic chunk layout follows
[Drumstick](https://drumstick.sourceforge.io/)'s WRK reader. Everything about audio
(the audio table, audio events and bundles) was worked out from real files and checked
against about 200 projects saved by Cakewalk versions up to Pro Audio 9.

All integers are little-endian. Strings are Windows-1252. "u8 string" means a `u8` length
followed by that many bytes; "u32 string" the same with a `u32` length.

## `.wrk` project files

```
"CAKEWALK"  0x1A  minor:u8  major:u8      header (versions 2.0 and 3.0 seen)
{ id:u8  len:u32  data[len] } ...          chunks
0xFF                                       end
```

Unknown chunks can be skipped using their length; cw2daw does so.

### Song-level chunks

| id | name | layout |
|---|---|---|
| 10 | TIMEBASE | `ppq:u16` (120, 192, 240 and 480 seen) |
| 26 | VARIABLE | 32-byte name (`Title`, `Author`, `Copyright`, …), then the value as the rest of the chunk |
| 8 | COMMENTS | `len:u16`, text |
| 15 | NTEMPO | `count:u16`, then `{tick:u32, gap 4, bpm×100:u16, gap 8}` |
| 4 | TEMPO (old) | same as NTEMPO, but whole bpm |
| 23 | METERKEY | `count:u16`, then `{measure:u16 (1-based), numerator:u8, log2(denominator):u8, key:i8}` |
| 5 | METER (old) | `count:u16`, then `{gap 4, measure:u16, numerator:u8, log2(denominator):u8, gap 4}` |
| 22 | STRTAB | event-type names: `Text`=1, `Lyric`=2, `MCICmd`=3, `Wave`=4 |
| 3, 11, 16, 21, 28, 31, 43, 46, 74 | | settings, timing format, MIDI thru, software version (74, e.g. "9.00.454"); not needed |

Meters are stored per measure; converting a measure number to ticks needs the meters before it.
Files can carry both METER and METERKEY, so entries at the same position must be de-duplicated.

### Tracks

**NTRACK (36)**, versions 3.0+:

```
track:u16  name:u8 string
bank:i16  patch:i16  volume:i16  pan:i16     -1 = not set
key:i8  velocity:i8                          transpose / velocity offset
gap 7
port:u8                                      0xFF = audio track
channel:i8                                   forced output channel 0-15, -1 = none
muted:u8  …
```

**TRACK (1)**, version 2.0: `track:u16`, two u8 strings (name and a second, usually blank
field), then `channel:i8, key:i8, velocity:i8, port:u8, selected:u8, muted:u8, loop:u8`.
Trailing fields can be missing. Old files add TRKNAME (24: `track:u16`, u8 string),
TRKPATCH (14: `track:u16, patch:u8`), TRKVOL (19: `track:u16, vol:i16, pan:i16`) and
TRKBANK (30: `track:u16, bank:i16`).

Pro Audio 9 files add chunks 47–78 per track (more mixer state). cw2daw ignores them.

### Events

**NSTREAM (45)**: one chunk per clip. A track can have many, including repeated copies.

```
track:u16  name:u8 string  count:u32
{ tick:u24  status:u8  data… } × count       ticks are absolute song positions
```

| status | data |
|---|---|
| `0x9n` note | `key:u8 velocity:u8 duration:u16` (no separate note-off) |
| `0xAn` `0xBn` `0xEn` | 2 bytes; pitch bend is LSB then MSB, 7 bits each, centre = `00 40` |
| `0xCn` `0xDn` | 1 byte |
| 1, 2, 3 | text, lyric, MCI command: u32 string |
| 4 | audio clip, see below |
| 5 | expression mark: `code:u16`, u32 string |
| 6 | hairpin: `code:u16, duration:u16, gap 4` |
| 8 | sysex: `bank:u8, len:u16, data` |

Events have no length field, so an unknown status means the rest of the chunk can't be read.
In the files tested only `0x80`–`0xEF`, 1–3 and 4 occur.

**STREAM (2)**, version 2.0: `track:u16, count:u16`, then fixed 8-byte events
`{tick:u24, status:u8, data1:u8, data2:u8, duration:u16}`.

### Audio

**Audio event** (status 4 inside NSTREAM):

```
start_sample:u32      absolute song position in samples (only in bundles; 0 in loose files)
unknown:u32           always 0 so far
name:u32 string       e.g. "Take12/0"
4 bytes               0x00 0x40 0x00 0x00 so far
region:u32            id of an entry in the audio table
```

In bundles, `start_sample` and the tick position (via the tempo map) agree exactly, so cw2daw
places clips by tick.

**Audio table (33)**:

```
"aud1"  size:u32  count:u32
{ id:u32  nseg:u32
  { source:u32  region_offset:u32  source_offset:u32  length:u32 } × nseg     all in sample frames
} × count
"fref"  count:u32
{ name:u32 string  path:u32 string } × count                                  source n = entry n (1-based)
```

A region is assembled from segments, each a range of one source file placed at
`region_offset` within the region. Several audio events can share a region.

Sources:

- **Bundles**: a single entry named `**` with an empty path, meaning the bundle's own audio pool.
- **Loose `.wrk` files**: Cakewalk's WAVEDATA files, e.g. name `CV12345a.WA~` and path
  `D:\MUSIC\WAVEDATA\OV12345a.TMP`. These are separate WAV files that are usually not kept
  with the project. cw2daw looks for them by file name with `--audio-dir`.

## `.bun` bundle files

A bundle is a RIFF/WAVE file with a project appended:

```
RIFF WAVE
  fmt         PCM (all files seen: 44.1 kHz, mono, 16-bit)
  PAD         optional padding
  data        the audio pool: every recording in the project, back to back
wrk4 len:u32  a complete .wrk file (CAKEWALK 3.0), outside the RIFF's declared size
```

The `wrk4` chunk follows the RIFF chunk, so ordinary WAV readers see only the audio pool.
The project's audio table addresses the pool by sample offset (source `**`). In every bundle
tested, all regions fall inside the pool, and the last region ends exactly at its end.

Some bundles have no `wrk4` chunk at all. They're plain WAV files, and cw2daw exports them as such.

## Unknowns

- The two constant fields in the audio event (`unknown:u32` and the `00 40 00 00` bytes).
- The volume field of audio tracks (probably not MIDI-style 0–127).
- Audio effects, envelopes and fades. Where these are stored hasn't been found yet.
