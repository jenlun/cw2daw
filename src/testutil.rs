//! Builders for synthetic WRK and bundle files used in tests.

#![cfg(test)]

/// Builds a WRK file chunk by chunk.
pub struct WrkBuilder {
    data: Vec<u8>,
}

impl WrkBuilder {
    pub fn new(major: u8) -> Self {
        let mut data = b"CAKEWALK\x1a".to_vec();
        data.extend([0, major]);
        Self { data }
    }

    pub fn chunk(mut self, id: u8, payload: &[u8]) -> Self {
        self.data.push(id);
        self.data.extend((payload.len() as u32).to_le_bytes());
        self.data.extend(payload);
        self
    }

    pub fn build(mut self) -> Vec<u8> {
        self.data.push(0xFF);
        self.data
    }
}

/// Little-endian payload builder.
#[derive(Default)]
pub struct P(pub Vec<u8>);

impl P {
    pub fn u8(mut self, v: u8) -> Self {
        self.0.push(v);
        self
    }
    pub fn u16(mut self, v: u16) -> Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    pub fn u24(mut self, v: u32) -> Self {
        self.0.extend(&v.to_le_bytes()[..3]);
        self
    }
    pub fn u32(mut self, v: u32) -> Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    pub fn bytes(mut self, b: &[u8]) -> Self {
        self.0.extend(b);
        self
    }
    /// u8 length + bytes.
    pub fn str8(self, s: &str) -> Self {
        self.u8(s.len() as u8).bytes(s.as_bytes())
    }
    /// u32 length + bytes.
    pub fn str32(self, s: &str) -> Self {
        self.u32(s.len() as u32).bytes(s.as_bytes())
    }
}

/// An NTRACK chunk payload.
pub fn ntrack(n: u16, name: &str, patch: i16, port: u8, channel: i8) -> Vec<u8> {
    P::default()
        .u16(n)
        .str8(name)
        .u16(0xFFFF) // bank
        .u16(patch as u16)
        .u16(100) // vol
        .u16(64) // pan
        .u8(0) // key
        .u8(0) // vel
        .bytes(&[0; 7])
        .u8(port)
        .u8(channel as u8)
        .u8(0) // muted
        .u8(0)
        .0
}

/// A RIFF/WAVE bundle: mono 16-bit 44.1 kHz `pcm` plus an optional trailing `wrk4` chunk.
pub fn bundle(pcm: &[u8], project: Option<&[u8]>) -> Vec<u8> {
    let mut riff = b"WAVEfmt ".to_vec();
    riff.extend(16u32.to_le_bytes());
    riff.extend(
        P::default()
            .u16(1)
            .u16(1)
            .u32(44100)
            .u32(88200)
            .u16(2)
            .u16(16)
            .0,
    );
    riff.extend(b"PAD ");
    riff.extend(6u32.to_le_bytes());
    riff.extend([0; 6]);
    riff.extend(b"data");
    riff.extend((pcm.len() as u32).to_le_bytes());
    riff.extend(pcm);
    let mut out = b"RIFF".to_vec();
    out.extend((riff.len() as u32).to_le_bytes());
    out.extend(riff);
    if let Some(p) = project {
        out.extend(b"wrk4");
        out.extend((p.len() as u32).to_le_bytes());
        out.extend(p);
    }
    out
}
