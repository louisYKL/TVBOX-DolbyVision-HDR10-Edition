//! Render-thread-only, bounded system-font rasterization for the GPU UI.
//!
//! AFontMatcher may return a tofu font: a match is NOT proof of coverage. We
//! verify cmap coverage and an outline for every visible non-whitespace scalar.
//! TTC/OTC collection indices share one immutable file allocation. FontRef is
//! borrowed locally, never stored with an invented/static backing-data lifetime.
//! This is scalar Chinese/ASCII layout, not complex-script shaping/color emoji.
//! Construction strictly checks base Chinese/Latin font access and outlines.
//! Later unsupported/bitmap-only glyphs or unavailable optional fallback fonts
//! produce visible crossed boxes, not a blank label or a failed entire scene.

use super::UiError;
use ab_glyph::{point, Font, FontRef, ScaleFont};
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_void, CStr, CString};
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Arc;

const MAX_FONTS: usize = 4;
const MAX_FONT_BYTES: usize = 32 * 1024 * 1024;
const MAX_GLYPHS: usize = 512;
const MAX_GLYPH_BYTES: usize = 2 * 1024 * 1024;
pub(super) const GLYPH_SIDE: u32 = 256;

/// Android's NotoColorEmoji is a CBDT bitmap font. The Rust GPU text path
/// intentionally rasterizes outline fonts, so color emoji cannot be uploaded
/// through the same alpha atlas. Map common playlist emoji to monochrome
/// outline symbols and use a bounded dot for the remaining emoji ranges. This
/// keeps channel names readable and prevents tofu boxes or dropped labels.
fn outline_fallback(character: char) -> char {
    match character {
        '❤' => '♥',
        // Variation selectors and joiners carry presentation metadata. They
        // have no standalone outline glyph, so keep them zero-information
        // instead of turning an unrelated preceding emoji into a heart.
        '\u{FE0F}' | '\u{200D}' => ' ',
        '⭐' | '🌟' => '★',
        '🌺' | '🌸' | '🌹' | '🌻' => '✿',
        '🔥' | '💥' => '▲',
        '🎬' | '📺' => '▣',
        '🍡' | '🍎' | '🍓' | '🍉' | '🍇' | '🍊' => '●',
        '😀' | '😃' | '😄' | '😁' | '😂' | '🤣' | '😍' | '😘' => '●',
        c if (0x1F000..=0x1FAFF).contains(&(c as u32))
            || (0x2600..=0x27BF).contains(&(c as u32)) =>
        {
            '●'
        }
        c => c,
    }
}

#[link(name = "android")]
extern "C" {
    fn AFontMatcher_create() -> *mut c_void;
    fn AFontMatcher_destroy(matcher: *mut c_void);
    fn AFontMatcher_setLocales(matcher: *mut c_void, locales: *const c_char);
    fn AFontMatcher_match(
        matcher: *const c_void,
        family: *const c_char,
        text: *const u16,
        length: u32,
        run_length: *mut u32,
    ) -> *mut c_void;
    fn AFont_close(font: *mut c_void);
    fn AFont_getFontFilePath(font: *const c_void) -> *const c_char;
    fn AFont_getCollectionIndex(font: *const c_void) -> usize;
}

struct MatchedFont(*mut c_void);
impl Drop for MatchedFont {
    fn drop(&mut self) {
        unsafe { AFont_close(self.0) }
    }
}

struct Face {
    path: PathBuf,
    index: u32,
    families: u32,
    // Arc<Vec<u8>>, rather than Arc<[u8]>, avoids copying the large Vec into a
    // second allocation during conversion. Different TTC indices clone this Arc.
    bytes: Arc<Vec<u8>>,
}
impl Face {
    fn font(&self) -> Result<FontRef<'_>, UiError> {
        FontRef::try_from_slice_and_index(self.bytes.as_slice(), self.index)
            .map_err(|_| UiError::Font("matched system font format is unsupported"))
    }
}

pub(super) struct GlyphBitmap {
    pub advance: f32,
    pub ascent: f32,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    bold: bool,
    family: u8,
    character: char,
    pixels: u16,
}

pub(super) struct FontCache {
    matcher: *mut c_void,
    faces: Vec<Face>,
    families: Vec<CString>,
    // Counts unique file storage only, not each collection face's Arc handle.
    font_bytes: usize,
    glyphs: HashMap<Key, Arc<GlyphBitmap>>,
    order: VecDeque<Key>,
    glyph_bytes: usize,
}

impl FontCache {
    pub fn new() -> Result<Self, UiError> {
        let matcher = unsafe { AFontMatcher_create() };
        if matcher.is_null() {
            return Err(UiError::Font("AFontMatcher_create failed"));
        }
        unsafe { AFontMatcher_setLocales(matcher, b"zh-CN,en-US\0".as_ptr().cast()) };
        let mut cache = Self {
            matcher,
            faces: Vec::new(),
            families: vec![
                CString::new("sans-serif").map_err(|_| UiError::Font("invalid default family"))?
            ],
            font_bytes: 0,
            glyphs: HashMap::new(),
            order: VecDeque::new(),
            glyph_bytes: 0,
        };
        // Do NOT use the optional-glyph replacement path here. Broken base
        // Chinese/Latin fonts must remain explicit initialization errors.
        cache.raster_glyph('A', 24, 0)?;
        cache.raster_glyph('中', 24, 0)?;
        Ok(cache)
    }

    fn match_face(&mut self, character: char, family: u8) -> Result<usize, UiError> {
        let family_bit = 1u32 << family;
        for (index, face) in self.faces.iter().enumerate() {
            if face.families & family_bit != 0 && face.font()?.glyph_id(character).0 != 0 {
                return Ok(index);
            }
        }
        let mut utf16 = [0u16; 2];
        let encoded = character.encode_utf16(&mut utf16);
        let matched = MatchedFont(unsafe {
            AFontMatcher_match(
                self.matcher,
                self.families[family as usize].as_ptr(),
                encoded.as_ptr(),
                encoded.len() as u32,
                std::ptr::null_mut(),
            )
        });
        if matched.0.is_null() {
            return Err(UiError::MissingGlyph(character));
        }
        let path = unsafe { AFont_getFontFilePath(matched.0) };
        if path.is_null() {
            return Err(UiError::Font("font matcher returned no file path"));
        }
        let path_bytes = unsafe { CStr::from_ptr(path) }.to_bytes();
        if path_bytes.len() > 4096 {
            return Err(UiError::Font("font path exceeds limit"));
        }
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(path_bytes));
        if !path.is_absolute() {
            return Err(UiError::Font("system font path is not absolute"));
        }
        let index = u32::try_from(unsafe { AFont_getCollectionIndex(matched.0) })
            .map_err(|_| UiError::Font("font collection index exceeds u32"))?;
        if let Some(position) = self
            .faces
            .iter()
            .position(|face| face.path == path && face.index == index)
        {
            self.faces[position].families |= family_bit;
            if self.faces[position].font()?.glyph_id(character).0 == 0 {
                return Err(UiError::MissingGlyph(character));
            }
            return Ok(position);
        }
        if self.faces.len() >= MAX_FONTS {
            return Err(UiError::Font("system font cache exceeds four faces"));
        }
        let existing = self
            .faces
            .iter()
            .find(|face| face.path == path)
            .map(|face| face.bytes.clone());
        let (bytes, new_storage) = if let Some(bytes) = existing {
            (bytes, false)
        } else {
            let mut file =
                File::open(&path).map_err(|_| UiError::Font("cannot open matched system font"))?;
            let length = usize::try_from(
                file.metadata()
                    .map_err(|_| UiError::Font("cannot stat system font"))?
                    .len(),
            )
            .map_err(|_| UiError::Font("font file size overflow"))?;
            if length == 0 || length > MAX_FONT_BYTES || self.font_bytes + length > MAX_FONT_BYTES {
                return Err(UiError::Font("unique system font storage exceeds 32 MiB"));
            }
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(length)
                .map_err(|_| UiError::Font("font allocation failed"))?;
            bytes.resize(length, 0);
            file.read_exact(&mut bytes)
                .map_err(|_| UiError::Font("cannot read complete system font"))?;
            (Arc::new(bytes), true)
        };
        let face = Face {
            path,
            index,
            families: family_bit,
            bytes,
        };
        let has_glyph = face.font()?.glyph_id(character).0 != 0;
        if new_storage {
            self.font_bytes += face.bytes.len();
        }
        // Retain even a valid tofu face: later matcher results can find this
        // shared file rather than repeatedly allocating it for missing scalars.
        self.faces.push(face);
        if !has_glyph {
            return Err(UiError::MissingGlyph(character));
        }
        Ok(self.faces.len() - 1)
    }

    fn raster_glyph(
        &mut self,
        character: char,
        pixels: u16,
        family: u8,
    ) -> Result<GlyphBitmap, UiError> {
        let position = self.match_face(character, family)?;
        let font = self.faces[position].font()?;
        let scaled = font.as_scaled(pixels as f32);
        let id = font.glyph_id(character);
        let advance = scaled.h_advance(id);
        let ascent = scaled.ascent();
        if !advance.is_finite() || !ascent.is_finite() || advance < 0.0 {
            return Err(UiError::Font("invalid font metrics"));
        }
        let mut bitmap = GlyphBitmap {
            advance,
            ascent,
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            alpha: Vec::new(),
        };
        if let Some(outline) =
            font.outline_glyph(id.with_scale_and_position(pixels as f32, point(0.0, 0.0)))
        {
            let bounds = outline.px_bounds();
            let width = bounds.width();
            let height = bounds.height();
            if !width.is_finite()
                || !height.is_finite()
                || width < 0.0
                || height < 0.0
                || width > GLYPH_SIDE as f32
                || height > GLYPH_SIDE as f32
            {
                return Err(UiError::Font("glyph exceeds 256 pixel bound"));
            }
            bitmap.left = bounds.min.x as i32;
            bitmap.top = bounds.min.y as i32;
            bitmap.width = width as u32;
            bitmap.height = height as u32;
            let size = bitmap.width as usize * bitmap.height as usize;
            bitmap
                .alpha
                .try_reserve_exact(size)
                .map_err(|_| UiError::Font("glyph allocation failed"))?;
            bitmap.alpha.resize(size, 0);
            outline.draw(|x, y, coverage| {
                if x < bitmap.width && y < bitmap.height {
                    bitmap.alpha[y as usize * bitmap.width as usize + x as usize] =
                        (coverage.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
            });
            if !character.is_whitespace() && !bitmap.alpha.iter().any(|alpha| *alpha != 0) {
                return Err(UiError::MissingGlyph(character));
            }
        } else if !character.is_whitespace() {
            return Err(UiError::MissingGlyph(character));
        }
        Ok(bitmap)
    }

    fn replacement(pixels: u16) -> Result<GlyphBitmap, UiError> {
        let width = (u32::from(pixels) * 3 / 4).max(6);
        let height = u32::from(pixels);
        let stroke = (u32::from(pixels) / 12).max(1);
        let ascent = (pixels as f32 * 0.8).round();
        let mut alpha = Vec::new();
        let length = width as usize * height as usize;
        alpha
            .try_reserve_exact(length)
            .map_err(|_| UiError::Font("replacement glyph allocation failed"))?;
        alpha.resize(length, 0);
        for y in 0..height {
            for x in 0..width {
                let diagonal = x * (height - 1) / (width - 1);
                if x < stroke
                    || y < stroke
                    || x >= width - stroke
                    || y >= height - stroke
                    || y.abs_diff(diagonal) < stroke
                    || y.abs_diff(height - 1 - diagonal) < stroke
                {
                    alpha[y as usize * width as usize + x as usize] = 255;
                }
            }
        }
        Ok(GlyphBitmap {
            advance: width as f32 + 2.0,
            ascent,
            left: 0,
            top: -(ascent as i32),
            width,
            height,
            alpha,
        })
    }

    pub fn glyph(&mut self, character: char, pixels: u16) -> Result<Arc<GlyphBitmap>, UiError> {
        self.glyph_for_style(character, pixels, None, false)
    }

    /// Match static ASS font families through the public NDK matcher. At most
    /// 16 short names are retained; aliases of a TTC face share its file bytes.
    /// Unavailable/over-budget optional families fall back to the validated base
    /// family before a visible box is needed. Bold uses coverage-mask dilation,
    /// italic uses a GL shear; neither pins another large CJK weight file.
    pub fn glyph_for_style(
        &mut self,
        character: char,
        pixels: u16,
        name: Option<&str>,
        bold: bool,
    ) -> Result<Arc<GlyphBitmap>, UiError> {
        if !(8..=96).contains(&pixels) {
            return Err(UiError::Font("font size outside bounded range"));
        }
        let character = outline_fallback(character);
        let name = name.unwrap_or("sans-serif").trim();
        let family = if let Some(index) = self
            .families
            .iter()
            .position(|family| family.as_bytes() == name.as_bytes())
        {
            index as u8
        } else if !name.is_empty() && name.len() <= 256 && self.families.len() < 16 {
            if let Ok(name) = CString::new(name) {
                self.families.push(name);
                (self.families.len() - 1) as u8
            } else {
                0
            }
        } else {
            0
        };
        let key = Key {
            bold,
            family,
            character,
            pixels,
        };
        if let Some(glyph) = self.glyphs.get(&key) {
            return Ok(glyph.clone());
        }
        let raster = self
            .raster_glyph(character, pixels, family)
            .or_else(|error| {
                if family != 0 {
                    self.raster_glyph(character, pixels, 0)
                } else {
                    Err(error)
                }
            });
        let mut bitmap = match raster {
            Ok(bitmap) => bitmap,
            // Construction already validated the two required base fonts.
            // Unsupported optional fonts/glyphs must not destroy the rest of a
            // valid label. A visible crossed box makes substitution unambiguous.
            Err(UiError::MissingGlyph(_)) | Err(UiError::Font(_)) => Self::replacement(pixels)?,
            Err(error) => return Err(error),
        };
        if bold && !bitmap.alpha.is_empty() {
            let stroke = (u32::from(pixels) / 32).clamp(1, 3);
            if bitmap.width + stroke <= GLYPH_SIDE {
                let width = bitmap.width + stroke;
                let mut alpha = Vec::new();
                let length = width as usize * bitmap.height as usize;
                alpha
                    .try_reserve_exact(length)
                    .map_err(|_| UiError::Font("bold glyph allocation failed"))?;
                alpha.resize(length, 0);
                for y in 0..bitmap.height {
                    for x in 0..bitmap.width {
                        let coverage = bitmap.alpha[(y * bitmap.width + x) as usize];
                        for dx in 0..=stroke {
                            let index = (y * width + x + dx) as usize;
                            alpha[index] = alpha[index].max(coverage);
                        }
                    }
                }
                bitmap.width = width;
                bitmap.advance += stroke as f32;
                bitmap.alpha = alpha;
            }
        }
        while self.glyphs.len() >= MAX_GLYPHS
            || self.glyph_bytes + bitmap.alpha.len() > MAX_GLYPH_BYTES
        {
            if let Some(old) = self.order.pop_front() {
                if let Some(glyph) = self.glyphs.remove(&old) {
                    self.glyph_bytes -= glyph.alpha.len();
                }
            } else {
                break;
            }
        }
        let bitmap = Arc::new(bitmap);
        self.glyph_bytes += bitmap.alpha.len();
        self.order.push_back(key);
        self.glyphs.insert(key, bitmap.clone());
        Ok(bitmap)
    }
}

impl Drop for FontCache {
    fn drop(&mut self) {
        unsafe { AFontMatcher_destroy(self.matcher) }
    }
}
