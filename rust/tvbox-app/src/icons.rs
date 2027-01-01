//! The original seven Home vector drawables, rasterized by Rust (no Java view
//! subclass or replacement artwork). Nonzero winding, SVG elliptical arcs and
//! cubic/smooth curves preserve the actual legacy paths. Small immutable RGBA
//! icons are initialized once and share the renderer's bounded texture cache.
use crate::poster::DecodedPoster;
use quick_xml::{events::Event, Reader};
use std::sync::{Arc, OnceLock};

const SIDE: u32 = 80; // legacy 40 design units, sufficient for the 1080p UI raster
const AA: usize = 4;
const MAX_EDGES: usize = 8192;
const RESOURCES: [(&str, &str); 7] = [
    (
        "历史",
        include_str!("../android/res/drawable/icon_history.xml"),
    ),
    (
        "直播",
        include_str!("../android/res/drawable/icon_live.xml"),
    ),
    (
        "搜索",
        include_str!("../android/res/drawable/icon_search.xml"),
    ),
    (
        "推送",
        include_str!("../android/res/drawable/icon_push.xml"),
    ),
    (
        "收藏",
        include_str!("../android/res/drawable/icon_collect.xml"),
    ),
    (
        "本地",
        include_str!("../android/res/drawable/icon_folder.xml"),
    ),
    (
        "设置",
        include_str!("../android/res/drawable/icon_setting.xml"),
    ),
];
pub fn home_icon(label: &str) -> Option<&'static DecodedPoster> {
    static ICONS: OnceLock<Vec<(&'static str, DecodedPoster)>> = OnceLock::new();
    ICONS
        .get_or_init(|| {
            RESOURCES
                .iter()
                .filter_map(|&(name, xml)| rasterize(xml, SIDE).map(|image| (name, image)))
                .collect()
        })
        .iter()
        .find(|(name, _)| *name == label)
        .map(|(_, image)| image)
}
/// Original icon_video.png alpha, area-downsampled from 200 to 80 pixels at
/// build-time. Fixed RLE avoids an extra image codec, JNI call or texture per row.
pub fn video_icon() -> &'static DecodedPoster {
    static ICON: OnceLock<DecodedPoster> = OnceLock::new();
    ICON.get_or_init(|| {
        let mut bytes = include_str!("../assets/video-icon-alpha.hex")
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace());
        let mut rgba = Vec::with_capacity((SIDE * SIDE * 4) as usize);
        let hex = |byte: u8| (byte as char).to_digit(16).map(|value| value as u8);
        let mut valid = true;
        while let Some(first) = bytes.next() {
            let Some(second) = bytes.next() else {
                valid = false;
                break;
            };
            let Some(alpha_high) = bytes.next() else {
                valid = false;
                break;
            };
            let Some(alpha_low) = bytes.next() else {
                valid = false;
                break;
            };
            let (Some(high), Some(low), Some(alpha_high), Some(alpha_low)) =
                (hex(first), hex(second), hex(alpha_high), hex(alpha_low))
            else {
                valid = false;
                break;
            };
            let count = high * 16 + low;
            let alpha = alpha_high * 16 + alpha_low;
            if count == 0
                || rgba.len().saturating_add(usize::from(count) * 4) > (SIDE * SIDE * 4) as usize
            {
                valid = false;
                break;
            }
            for _ in 0..count {
                rgba.extend_from_slice(&[alpha, alpha, alpha, alpha]);
            }
        }
        if !valid || rgba.len() != (SIDE * SIDE * 4) as usize {
            rgba.clear();
            rgba.resize((SIDE * SIDE * 4) as usize, 0);
        }
        DecodedPoster {
            width: SIDE,
            height: SIDE,
            rgba: rgba.into(),
        }
    })
}

#[cfg(test)]
mod video_tests {
    #[test]
    fn original_video_icon_is_bounded_premultiplied_and_cached() {
        let icon = super::video_icon();
        assert!(icon.validate());
        assert!(std::ptr::eq(icon, super::video_icon()));
        assert!(icon
            .rgba
            .chunks_exact(4)
            .all(|p| p[0] == p[3] && p[1] == p[3] && p[2] == p[3]));
        assert!(icon.rgba.chunks_exact(4).any(|p| p[3] == 255));
        assert_eq!(icon.rgba[3], 0);
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Point {
    x: f64,
    y: f64,
}
impl Point {
    fn add(self, b: Self) -> Self {
        Self {
            x: self.x + b.x,
            y: self.y + b.y,
        }
    }
    fn sub(self, b: Self) -> Self {
        Self {
            x: self.x - b.x,
            y: self.y - b.y,
        }
    }
    fn mul(self, n: f64) -> Self {
        Self {
            x: self.x * n,
            y: self.y * n,
        }
    }
    fn length(self) -> f64 {
        self.x.hypot(self.y)
    }
}
#[derive(Clone, Copy)]
struct Edge {
    a: Point,
    b: Point,
}
struct Numbers<'a> {
    bytes: &'a [u8],
    pos: usize,
}
impl Numbers<'_> {
    fn separators(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b',')
        {
            self.pos += 1;
        }
    }
    fn number(&mut self) -> Option<f64> {
        self.separators();
        let first = self.pos;
        if self
            .bytes
            .get(self.pos)
            .is_some_and(|b| matches!(*b, b'+' | b'-'))
        {
            self.pos += 1;
        }
        let mut digits = false;
        while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
            digits = true;
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
                digits = true;
            }
        }
        if !digits {
            return None;
        }
        if self
            .bytes
            .get(self.pos)
            .is_some_and(|b| matches!(*b, b'e' | b'E'))
        {
            self.pos += 1;
            if self
                .bytes
                .get(self.pos)
                .is_some_and(|b| matches!(*b, b'+' | b'-'))
            {
                self.pos += 1;
            }
            let exp = self.pos;
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
            if self.pos == exp {
                return None;
            }
        }
        let value: f64 = std::str::from_utf8(&self.bytes[first..self.pos])
            .ok()?
            .parse()
            .ok()?;
        (value.is_finite() && value.abs() <= 1_000_000.0).then_some(value)
    }
    fn point(&mut self, origin: Point) -> Option<Point> {
        Some(
            Point {
                x: self.number()?,
                y: self.number()?,
            }
            .add(origin),
        )
    }
}
struct Path {
    edges: Vec<Edge>,
    scale: Point,
}
impl Path {
    fn scaled(&self, p: Point) -> Point {
        Point {
            x: p.x * self.scale.x,
            y: p.y * self.scale.y,
        }
    }
    fn line(&mut self, a: Point, b: Point) -> Option<()> {
        if ![a.x, a.y, b.x, b.y].iter().all(|v| v.is_finite()) {
            return None;
        }
        if self.edges.len() >= MAX_EDGES {
            return None;
        }
        if a.y != b.y {
            self.edges.push(Edge {
                a: self.scaled(a),
                b: self.scaled(b),
            });
        }
        Some(())
    }
    fn cubic(&mut self, a: Point, b: Point, c: Point, d: Point) -> Option<()> {
        let length = self.scaled(b.sub(a)).length()
            + self.scaled(c.sub(b)).length()
            + self.scaled(d.sub(c)).length();
        let steps = (length / 0.5).ceil().clamp(4.0, 2048.0) as usize;
        let mut previous = a;
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let q = 1.0 - t;
            let p = a
                .mul(q * q * q)
                .add(b.mul(3.0 * q * q * t))
                .add(c.mul(3.0 * q * t * t))
                .add(d.mul(t * t * t));
            self.line(previous, p)?;
            previous = p;
        }
        Some(())
    }
    fn arc(
        &mut self,
        a: Point,
        mut rx: f64,
        mut ry: f64,
        angle: f64,
        large: bool,
        sweep: bool,
        b: Point,
    ) -> Option<()> {
        if a.sub(b).length() < 1e-9 {
            return Some(());
        }
        rx = rx.abs();
        ry = ry.abs();
        if rx == 0.0 || ry == 0.0 {
            return self.line(a, b);
        }
        let phi = angle.to_radians();
        let (sin, cos) = phi.sin_cos();
        let delta = a.sub(b).mul(0.5);
        let x = cos * delta.x + sin * delta.y;
        let y = -sin * delta.x + cos * delta.y;
        let lambda = x * x / (rx * rx) + y * y / (ry * ry);
        if lambda > 1.0 {
            let f = lambda.sqrt();
            rx *= f;
            ry *= f;
        }
        let denominator = rx * rx * y * y + ry * ry * x * x;
        let factor = ((rx * rx * ry * ry - denominator).max(0.0) / denominator).sqrt()
            * if large == sweep { -1.0 } else { 1.0 };
        let cxp = factor * rx * y / ry;
        let cyp = -factor * ry * x / rx;
        let middle = a.add(b).mul(0.5);
        let center = Point {
            x: cos * cxp - sin * cyp + middle.x,
            y: sin * cxp + cos * cyp + middle.y,
        };
        let u = Point {
            x: (x - cxp) / rx,
            y: (y - cyp) / ry,
        };
        let v = Point {
            x: (-x - cxp) / rx,
            y: (-y - cyp) / ry,
        };
        let start = u.y.atan2(u.x);
        let mut delta_angle = (u.x * v.y - u.y * v.x).atan2(u.x * v.x + u.y * v.y);
        if !sweep && delta_angle > 0.0 {
            delta_angle -= std::f64::consts::TAU;
        }
        if sweep && delta_angle < 0.0 {
            delta_angle += std::f64::consts::TAU;
        }
        let physical_radius = (rx.max(ry) * self.scale.x.max(self.scale.y)).max(0.03);
        let step_angle = (2.0 * (1.0 - 0.03 / physical_radius).clamp(-1.0, 1.0).acos()).max(0.001);
        let steps = (delta_angle.abs() / step_angle).ceil().clamp(1.0, 2048.0) as usize;
        let mut previous = a;
        for i in 1..=steps {
            let theta = start + delta_angle * i as f64 / steps as f64;
            let (s, c) = theta.sin_cos();
            let p = if i == steps {
                b
            } else {
                Point {
                    x: center.x + cos * rx * c - sin * ry * s,
                    y: center.y + sin * rx * c + cos * ry * s,
                }
            };
            self.line(previous, p)?;
            previous = p;
        }
        Some(())
    }
}
fn flatten(data: &str, scale: Point) -> Option<Vec<Edge>> {
    if data.len() > 64 * 1024 {
        return None;
    }
    let mut numbers = Numbers {
        bytes: data.as_bytes(),
        pos: 0,
    };
    let mut path = Path {
        edges: Vec::new(),
        scale,
    };
    let mut current = Point::default();
    let mut start = current;
    let mut control = current;
    let mut previous = 0;
    let mut command = 0u8;
    let mut started = false;
    loop {
        numbers.separators();
        let Some(&next) = numbers.bytes.get(numbers.pos) else {
            break;
        };
        if next.is_ascii_alphabetic() {
            command = next;
            numbers.pos += 1;
        }
        if command == 0 {
            return None;
        }
        let origin = if command.is_ascii_lowercase() {
            current
        } else {
            Point::default()
        };
        let upper = command.to_ascii_uppercase();
        match upper {
            b'M' => {
                let p = numbers.point(origin)?;
                if started {
                    path.line(current, start)?;
                }
                current = p;
                start = p;
                started = true;
                command = if command.is_ascii_lowercase() {
                    b'l'
                } else {
                    b'L'
                };
            }
            b'L' => {
                let p = numbers.point(origin)?;
                path.line(current, p)?;
                current = p;
            }
            b'H' => {
                let p = Point {
                    x: numbers.number()? + origin.x,
                    y: current.y,
                };
                path.line(current, p)?;
                current = p;
            }
            b'V' => {
                let p = Point {
                    x: current.x,
                    y: numbers.number()? + origin.y,
                };
                path.line(current, p)?;
                current = p;
            }
            b'C' => {
                let b = numbers.point(origin)?;
                let c = numbers.point(origin)?;
                let d = numbers.point(origin)?;
                path.cubic(current, b, c, d)?;
                current = d;
                control = c;
            }
            b'S' => {
                let b = if matches!(previous, b'C' | b'S') {
                    current.mul(2.0).sub(control)
                } else {
                    current
                };
                let c = numbers.point(origin)?;
                let d = numbers.point(origin)?;
                path.cubic(current, b, c, d)?;
                current = d;
                control = c;
            }
            b'Q' | b'T' => {
                let b = if upper == b'Q' {
                    numbers.point(origin)?
                } else if matches!(previous, b'Q' | b'T') {
                    current.mul(2.0).sub(control)
                } else {
                    current
                };
                let d = numbers.point(origin)?;
                path.cubic(
                    current,
                    current.add(b.sub(current).mul(2.0 / 3.0)),
                    d.add(b.sub(d).mul(2.0 / 3.0)),
                    d,
                )?;
                current = d;
                control = b;
            }
            b'A' => {
                let rx = numbers.number()?;
                let ry = numbers.number()?;
                let rotation = numbers.number()?;
                let large = numbers.number()?;
                let sweep = numbers.number()?;
                if !matches!(large, 0.0 | 1.0) || !matches!(sweep, 0.0 | 1.0) {
                    return None;
                }
                let d = numbers.point(origin)?;
                path.arc(current, rx, ry, rotation, large == 1.0, sweep == 1.0, d)?;
                current = d;
            }
            b'Z' => {
                path.line(current, start)?;
                current = start;
                started = false;
                command = 0;
            }
            _ => return None,
        }
        previous = upper;
    }
    if started {
        path.line(current, start)?;
    }
    (!path.edges.is_empty()).then_some(path.edges)
}
fn color(value: &str) -> Option<[u8; 4]> {
    let value = value.strip_prefix('#')?;
    let rgba = match value.len() {
        3 => {
            let v = u16::from_str_radix(value, 16).ok()?;
            [
                ((v >> 8) as u8) * 17,
                (((v >> 4) & 15) as u8) * 17,
                ((v & 15) as u8) * 17,
                255,
            ]
        }
        6 => {
            let v = u32::from_str_radix(value, 16).ok()?;
            [(v >> 16) as u8, (v >> 8) as u8, v as u8, 255]
        }
        8 => {
            let v = u32::from_str_radix(value, 16).ok()?;
            [(v >> 16) as u8, (v >> 8) as u8, v as u8, (v >> 24) as u8]
        }
        _ => return None,
    };
    Some(rgba)
}
fn fill(rgba: &mut [u8], side: usize, edges: &[Edge], color: [u8; 4]) {
    let mut coverage = vec![0u8; side * side];
    let mut crossings = Vec::<(f64, i32)>::with_capacity(edges.len());
    for sy in 0..side * AA {
        crossings.clear();
        let y = (sy as f64 + 0.5) / AA as f64;
        for e in edges {
            if (e.a.y <= y && e.b.y > y) || (e.b.y <= y && e.a.y > y) {
                let x = e.a.x + (y - e.a.y) * (e.b.x - e.a.x) / (e.b.y - e.a.y);
                crossings.push((x, if e.b.y > e.a.y { 1 } else { -1 }));
            }
        }
        crossings.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut winding = 0;
        let mut left = 0.0;
        for &(x, change) in &crossings {
            if winding != 0 {
                let first = (left * AA as f64 - 0.5)
                    .ceil()
                    .clamp(0.0, (side * AA) as f64) as usize;
                let end = (x * AA as f64 - 0.5).ceil().clamp(0.0, (side * AA) as f64) as usize;
                for sx in first..end {
                    coverage[(sy / AA) * side + sx / AA] += 1;
                }
            }
            left = x;
            winding += change;
        }
    }
    for (dst, c) in rgba.chunks_exact_mut(4).zip(coverage) {
        let alpha = (u32::from(color[3]) * u32::from(c) + (AA * AA / 2) as u32) / (AA * AA) as u32;
        for channel in 0..3 {
            dst[channel] = ((u32::from(color[channel]) * alpha
                + u32::from(dst[channel]) * (255 - alpha)
                + 127)
                / 255) as u8;
        }
        dst[3] = (alpha + (u32::from(dst[3]) * (255 - alpha) + 127) / 255) as u8;
    }
}
fn rasterize(xml: &str, side: u32) -> Option<DecodedPoster> {
    if side == 0 || side > 240 || xml.len() > 64 * 1024 {
        return None;
    }
    let mut reader = Reader::from_str(xml);
    let mut viewport = Point::default();
    let mut rgba = vec![0u8; (side * side * 4) as usize];
    let mut paths = 0;
    loop {
        match reader.read_event().ok()? {
            Event::Start(tag) | Event::Empty(tag) => {
                let mut data = None;
                let mut ink = None;
                for attr in tag.attributes() {
                    let attr = attr.ok()?;
                    let key = attr.key.local_name();
                    let value = attr.unescape_value().ok()?;
                    match (tag.local_name().as_ref(), key.as_ref()) {
                        (b"vector", b"viewportWidth") => viewport.x = value.parse().ok()?,
                        (b"vector", b"viewportHeight") => viewport.y = value.parse().ok()?,
                        (b"path", b"pathData") => data = Some(value.into_owned()),
                        (b"path", b"fillColor") => ink = Some(color(&value)?),
                        _ => {}
                    }
                }
                if let Some(data) = data {
                    if paths == 16
                        || !viewport.x.is_finite()
                        || !viewport.y.is_finite()
                        || viewport.x <= 0.0
                        || viewport.y <= 0.0
                    {
                        return None;
                    }
                    let edges = flatten(
                        &data,
                        Point {
                            x: side as f64 / viewport.x,
                            y: side as f64 / viewport.y,
                        },
                    )?;
                    fill(&mut rgba, side as usize, &edges, ink?);
                    paths += 1;
                }
            }
            Event::DocType(_) => return None,
            Event::Eof => break,
            _ => {}
        }
    }
    (paths > 0).then(|| DecodedPoster {
        width: side,
        height: side,
        rgba: Arc::from(rgba),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_original_icons_have_pixels_and_share_immutable_storage() {
        for (name, xml) in RESOURCES {
            let bitmap =
                rasterize(xml, SIDE).unwrap_or_else(|| panic!("legacy vector failed: {name}"));
            assert!(bitmap.validate());
            assert!(bitmap.rgba.chunks_exact(4).filter(|p| p[3] != 0).count() > 100);
            assert!(bitmap
                .rgba
                .chunks_exact(4)
                .all(|p| p[..3].iter().all(|c| *c <= p[3])));
            assert!(Arc::ptr_eq(
                &home_icon(name).unwrap().rgba,
                &home_icon(name).unwrap().rgba
            ));
        }
        assert!(home_icon("not an original action").is_none());
    }
    #[test]
    fn winding_preserves_holes_and_closes_unclosed_subpaths() {
        let edges = flatten("M1 1h8v8H1z M3 3v4h4V3", Point { x: 1.0, y: 1.0 }).unwrap();
        let mut rgba = vec![0; 10 * 10 * 4];
        fill(&mut rgba, 10, &edges, [255; 4]);
        assert_eq!(rgba[(2 * 10 + 2) * 4 + 3], 255);
        assert_eq!(rgba[(5 * 10 + 5) * 4 + 3], 0);
        assert_eq!(rgba[3], 0);
    }
    #[test]
    fn curves_arcs_numbers_and_bad_input_are_checked() {
        let scale = Point { x: 1.0, y: 1.0 };
        for data in [
            "M1 1C2 9 8 9 9 1S8 0 1 1z",
            "M1 5a4 4 0 1 0 8 0a4 4 0 1 0 -8 0z",
            "M1e0 +1Q5 9 9 1T1 1z",
        ] {
            let edges = flatten(data, scale).unwrap();
            assert!(edges.len() < MAX_EDGES);
            assert!(edges
                .iter()
                .all(|e| [e.a.x, e.a.y, e.b.x, e.b.y].iter().all(|v| v.is_finite())));
        }
        for bad in [
            "Lbad",
            "M0 NaN",
            "M0 0a1 1 0 2 0 1 1",
            "M1e 2",
            "M1e99 0",
            "M0 0X1 2",
        ] {
            assert!(flatten(bad, scale).is_none());
        }
        assert_eq!(color("#FF202832"), Some([32, 40, 50, 255]));
    }
}
