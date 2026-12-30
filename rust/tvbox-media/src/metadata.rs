//! Parsers for *selected video* payloads only. Never search arbitrary container bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mastering {
    // R, G, B, white, in units of 0.00002.
    pub xy: [[u16; 2]; 4],
    pub max_nits: u16,
    pub min_1e4_nits: u16,
    pub cll: u16,
    pub fall: u16,
}

impl Mastering {
    fn checked(self) -> Option<Self> {
        let [r, g, b, w] = self.xy;
        let side = |a: [u16; 2], b: [u16; 2], p: [u16; 2]| {
            let d = |x: u16, y: u16| i64::from(x) - i64::from(y);
            d(b[0], a[0]) * d(p[1], a[1]) - d(b[1], a[1]) * d(p[0], a[0])
        };
        let orientation = side(r, g, b).signum();
        let valid = self
            .xy
            .iter()
            .all(|&[x, y]| x > 0 && y > 0 && u32::from(x) + u32::from(y) <= 50000)
            && orientation != 0
            && [side(r, g, w), side(g, b, w), side(b, r, w)]
                .iter()
                .all(|s| s.signum() == orientation)
            && (1..=10000).contains(&self.max_nits)
            && u32::from(self.min_1e4_nits) < u32::from(self.max_nits) * 10000
            && self.cll <= 10000
            && self.fall <= 10000
            && (self.cll == 0 || self.fall <= self.cll);
        valid.then_some(self)
    }

    /// Android MediaFormat.KEY_HDR_STATIC_INFO: descriptor type 1, little endian.
    pub fn android(data: &[u8]) -> Option<Self> {
        if data.len() != 25 || data[0] != 0 {
            return None;
        }
        let le = |i: usize| u16::from_le_bytes([data[i], data[i + 1]]);
        Self {
            xy: [1, 5, 9, 13].map(|i| [le(i), le(i + 2)]),
            max_nits: le(17),
            min_1e4_nits: le(19),
            cll: le(21),
            fall: le(23),
        }
        .checked()
    }

    fn sei(data: &[u8]) -> Option<Self> {
        if data.len() != 24 {
            return None;
        }
        let coord = |i: usize| u16::from_be_bytes([data[i], data[i + 1]]);
        let max = u32::from_be_bytes(data[16..20].try_into().ok()?);
        let min = u32::from_be_bytes(data[20..24].try_into().ok()?);
        if max > 10000 * 10000 {
            return None;
        }
        Self {
            xy: [8, 0, 4, 12].map(|i| [coord(i), coord(i + 2)]),
            max_nits: (max / 10000) as u16,
            min_1e4_nits: min.try_into().ok()?,
            cll: 0,
            fall: 0,
        }
        .checked()
    }
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}
impl Bits<'_> {
    fn get(&mut self, n: usize) -> Option<u32> {
        let mut value = 0;
        for _ in 0..n {
            value =
                (value << 1) | u32::from((self.data.get(self.pos / 8)? >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
        }
        Some(value)
    }
}

/// Registered ITU-T T.35, Samsung application 4. Accept only the single-window
/// HDR10+ profile. A matching 7-byte prefix alone is not dynamic metadata.
pub fn hdr10_plus(data: &[u8]) -> bool {
    fn parse(data: &[u8]) -> Option<()> {
        if data.len() > 4096 || !data.starts_with(&[0xb5, 0, 0x3c, 0, 1, 4, 1]) {
            return None;
        }
        let mut bits = Bits { data, pos: 56 };
        if bits.get(2)? != 1 || bits.get(27)? > 100_000_000 || bits.get(1)? != 0 {
            return None;
        }
        for _ in 0..4 {
            if bits.get(17)? > 100000 {
                return None;
            }
        }
        let count = bits.get(4)?;
        if count == 0 {
            return None;
        }
        let mut last = 0;
        for _ in 0..count {
            let percentile = bits.get(7)?;
            if percentile <= last || percentile > 100 || bits.get(17)? > 100000 {
                return None;
            }
            last = percentile;
        }
        if bits.get(10)? > 1000 || bits.get(1)? != 0 {
            return None;
        }
        if bits.get(1)? != 0 {
            bits.get(12)?;
            bits.get(12)?;
            for _ in 0..bits.get(4)? {
                bits.get(10)?;
            }
        }
        if bits.get(1)? != 0 {
            bits.get(6)?;
        }
        let padding = data.len() * 8 - bits.pos;
        (padding < 8 && bits.get(padding)? == 0).then_some(())
    }
    parse(data).is_some()
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Sei {
    pub mastering: Option<Mastering>,
    pub dynamic: bool,
}

/// One HEVC prefix/suffix SEI NAL, without a length field or start code. Reject
/// truncated payloads, broken emulation prevention and missing rbsp_trailing_bits.
pub fn hevc_sei(nal: &[u8]) -> Option<Sei> {
    if !(5..=8192).contains(&nal.len()) || !matches!(nal[0], 78 | 80) || !(1..=7).contains(&nal[1])
    {
        return None;
    }
    let mut rbsp = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for (i, &byte) in nal.iter().enumerate().skip(2) {
        if zeros >= 2 {
            if byte < 3 {
                return None;
            }
            if byte == 3 {
                if *nal.get(i + 1)? > 3 {
                    return None;
                }
                zeros = 0;
                continue;
            }
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        rbsp.push(byte);
    }
    if rbsp.pop()? != 0x80 {
        return None;
    }
    let mut payload = rbsp.as_slice();
    fn field(data: &mut &[u8]) -> Option<usize> {
        let mut sum = 0;
        loop {
            let (&first, rest) = data.split_first()?;
            *data = rest;
            sum += usize::from(first);
            if first != 255 {
                return Some(sum);
            }
        }
    }
    let mut result = Sei::default();
    let mut light = None;
    while !payload.is_empty() {
        let kind = field(&mut payload)?;
        let size = field(&mut payload)?;
        let body = payload.get(..size)?;
        payload = &payload[size..];
        match kind {
            137 if result.mastering.is_none() => result.mastering = Some(Mastering::sei(body)?),
            144 if size == 4 && light.is_none() => {
                light = Some((
                    u16::from_be_bytes([body[0], body[1]]),
                    u16::from_be_bytes([body[2], body[3]]),
                ))
            }
            137 | 144 => return None,
            4 => result.dynamic |= hdr10_plus(body),
            _ => {}
        }
    }
    if let (Some(mut m), Some((cll, fall))) = (result.mastering, light) {
        m.cll = cll;
        m.fall = fall;
        result.mastering = Some(m.checked()?);
    }
    Some(result)
}
