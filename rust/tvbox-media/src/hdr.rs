use crate::metadata::{hdr10_plus, Sei};

// Stable JNI projection. HDR discriminants are also Android Display.HdrCapabilities types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Unknown = 0,
    DolbyVision = 1,
    Hdr10 = 2,
    Hlg = 3,
    Hdr10Plus = 4,
    Sdr = 5,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Confidence {
    Insufficient,
    Confirmed,
    Conflict,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Reason {
    AwaitOutput,
    WrongTrack,
    Missing,
    Transfer,
    Mastering,
    Dynamic,
    NativeDv,
    TransferConflict,
    MetadataConflict,
    InvalidDv,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HdrDecision {
    pub playback_generation: u64,
    pub track: u32,
    pub mode: Mode,
    pub confidence: Confidence,
    pub reason: Reason,
    pub sources: u8,
}

pub const TRACK: u8 = 1;
pub const OUTPUT: u8 = 2;
pub const STATIC: u8 = 4;
pub const DYNAMIC: u8 = 8;
pub const NATIVE_DV: u8 = 16;
pub const SEI: u8 = 32;

#[derive(Clone, Copy, Debug, Default)]
pub struct Color<'a> {
    pub transfer: i32,
    pub static_info: &'a [u8],
    pub plus: &'a [u8],
}

#[derive(Debug)]
pub struct HdrEvidence<'a> {
    pub playback_generation: u64,
    pub track: u32,
    pub input: Color<'a>,
    // None until a real video decoder reports its output for this track.
    pub output: Option<Color<'a>>,
    // Only supplied for the actual native DV decoder, never for a compatible base.
    pub native_dv: Option<(u8, u8)>,
    pub sei: Option<&'a Sei>,
}

impl HdrDecision {
    pub fn pending(playback_generation: u64, track: u32) -> Self {
        Self {
            playback_generation,
            track,
            mode: Mode::Unknown,
            confidence: Confidence::Insufficient,
            sources: 0,
            reason: Reason::AwaitOutput,
        }
    }

    /// A stale event cannot even clear a newer decision. A missing or contradictory
    /// current output, on the other hand, must replace the previous decision.
    pub fn update(&mut self, evidence: &HdrEvidence<'_>) -> bool {
        if (self.playback_generation, self.track) != (evidence.playback_generation, evidence.track)
        {
            return false;
        }
        *self = evidence.decide();
        true
    }

    pub fn required_capability(self) -> u32 {
        match self.mode {
            Mode::Unknown | Mode::Sdr => 0,
            _ if self.confidence == Confidence::Confirmed => 1 << self.mode as u8,
            _ => 0,
        }
    }

    pub fn packed(self) -> u32 {
        self.mode as u32
            | (self.confidence as u32) << 8
            | (self.reason as u32) << 16
            | (self.sources as u32) << 24
    }
}

impl HdrEvidence<'_> {
    pub fn decide(&self) -> HdrDecision {
        let mut d = HdrDecision::pending(self.playback_generation, self.track);
        let Some(out) = self.output else { return d };
        let transfer = |v| match v {
            3 | 6 | 7 => v,
            _ => 0,
        };
        let (a, b) = (transfer(self.input.transfer), transfer(out.transfer));
        let static_in = crate::metadata::Mastering::android(self.input.static_info).is_some();
        let static_out = crate::metadata::Mastering::android(out.static_info).is_some();
        let plus_in = hdr10_plus(self.input.plus);
        let plus_out = hdr10_plus(out.plus);
        let sei_static = self.sei.is_some_and(|s| s.mastering.is_some());
        let sei_plus = self.sei.is_some_and(|s| s.dynamic);
        let mastering = static_in || static_out || sei_static;
        let dynamic = plus_in || plus_out || sei_plus;
        let dv = matches!(self.native_dv, Some((5 | 7 | 8, 1..=13)));
        if a != 0 || static_in || plus_in || dv {
            d.sources |= TRACK;
        }
        if b != 0 || static_out || plus_out || dv {
            d.sources |= OUTPUT;
        }
        if mastering {
            d.sources |= STATIC;
        }
        if dynamic {
            d.sources |= DYNAMIC;
        }
        if dv {
            d.sources |= NATIVE_DV;
        }
        if sei_static || sei_plus {
            d.sources |= SEI;
        }
        use Confidence::*;
        use Mode::*;
        use Reason::*;
        let t = if b == 0 { a } else { b };
        (d.mode, d.confidence, d.reason) = if a != 0 && b != 0 && a != b {
            (Unknown, Conflict, TransferConflict)
        } else if self.native_dv.is_some() && !dv {
            (Unknown, Insufficient, InvalidDv)
        } else if (t == 3 && (mastering || dynamic || dv))
            || (t == 7 && (dynamic || dv))
            || (dv && dynamic)
        {
            (Unknown, Conflict, MetadataConflict)
        } else if dv {
            (DolbyVision, Confirmed, NativeDv)
        } else if dynamic {
            (Hdr10Plus, Confirmed, Dynamic)
        } else if t == 7 {
            (Hlg, Confirmed, Transfer)
        } else if t == 6 {
            (Hdr10, Confirmed, Transfer)
        } else if mastering {
            (Hdr10, Confirmed, Mastering)
        } else if t == 3 {
            (Sdr, Confirmed, Transfer)
        } else {
            (Unknown, Insufficient, Missing)
        };
        d
    }
}
