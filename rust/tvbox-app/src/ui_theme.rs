//! Original Apple TV sRGB tokens. Improve readability by composing the original
//! dark panel beneath glass, not by replacing the theme or filtering native video.
//! All colors here belong to the independent UI layer.

pub(crate) type Color = [f32; 4];
const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    [
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        a as f32 / 255.0,
    ]
}
pub(crate) const BACKGROUND: Color = rgba(7, 11, 16, 255);
pub(crate) const BACKGROUND_SECONDARY: Color = rgba(13, 19, 27, 255);
pub(crate) const TEXT_PRIMARY: Color = rgba(242, 245, 249, 255);
pub(crate) const TEXT_SECONDARY: Color = rgba(194, 204, 216, 255);
pub(crate) const TEXT_MUTED: Color = rgba(143, 154, 170, 255);
pub(crate) const SELECTED_TEXT: Color = rgba(19, 32, 45, 255);
pub(crate) const PANEL: Color = rgba(22, 29, 38, 166);
pub(crate) const SHADOW: Color = rgba(0, 4, 8, 180);
const BASE_TOP: Color = rgba(26, 34, 45, 122);
const BASE_BOTTOM: Color = rgba(16, 24, 34, 146);
const FOCUS_TOP: Color = rgba(246, 251, 255, 242);
const FOCUS_BOTTOM: Color = rgba(218, 233, 244, 198);

pub(crate) fn alpha(mut color: Color, opacity: f32) -> Color {
    color[3] = opacity.clamp(0.0, 1.0);
    color
}
/// Straight-alpha source-over; the GPU premultiplies only once when painting.
fn over(top: Color, bottom: Color) -> Color {
    let a = top[3] + bottom[3] * (1.0 - top[3]);
    if a == 0.0 {
        return [0.0; 4];
    }
    [
        (top[0] * top[3] + bottom[0] * bottom[3] * (1.0 - top[3])) / a,
        (top[1] * top[3] + bottom[1] * bottom[3] * (1.0 - top[3])) / a,
        (top[2] * top[3] + bottom[2] * bottom[3] * (1.0 - top[3])) / a,
        a,
    ]
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct Material {
    pub top: Color,
    pub bottom: Color,
    pub primary: Color,
    pub secondary: Color,
}
impl Material {
    pub fn new(active: bool, enabled: bool) -> Self {
        // A single shader pass composes the core twice beneath the lens. Even
        // a bright video/poster cannot wash out idle or disabled text; labels
        // keep their own opacity instead of fading an entire control.
        let core = over(PANEL, PANEL);
        let (top, bottom) = if active && enabled {
            (FOCUS_TOP, FOCUS_BOTTOM)
        } else {
            (BASE_TOP, BASE_BOTTOM)
        };
        let (primary, secondary) = if !enabled {
            (TEXT_MUTED, TEXT_MUTED)
        } else if active {
            (SELECTED_TEXT, SELECTED_TEXT)
        } else {
            (TEXT_PRIMARY, TEXT_SECONDARY)
        };
        Self {
            top: over(top, core),
            bottom: over(bottom, core),
            primary,
            secondary,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn luminance(c: Color) -> f32 {
        let linear = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        linear(c[0]) * 0.2126 + linear(c[1]) * 0.7152 + linear(c[2]) * 0.0722
    }
    fn contrast(a: Color, b: Color) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
    #[test]
    fn preserves_original_theme_tokens_and_text_polarity() {
        assert_eq!(BACKGROUND, rgba(7, 11, 16, 255));
        assert_eq!(BACKGROUND_SECONDARY, rgba(13, 19, 27, 255));
        assert_eq!(Material::new(false, true).primary, TEXT_PRIMARY);
        assert_eq!(Material::new(false, true).secondary, TEXT_SECONDARY);
        assert_eq!(Material::new(true, true).primary, SELECTED_TEXT);
        assert_eq!(Material::new(true, false).primary, TEXT_MUTED);
        assert_eq!(alpha(SHADOW, 0.9)[..3], SHADOW[..3]);
    }
    #[test]
    fn dark_and_light_materials_keep_contrast_over_black_and_white_backdrops() {
        for active in [false, true] {
            for enabled in [false, true] {
                let material = Material::new(active, enabled);
                for surface in [material.top, material.bottom] {
                    for background in [rgba(0, 0, 0, 255), rgba(255, 255, 255, 255)] {
                        let surface = over(surface, background);
                        // Conservative interior haze for the restrained idle
                        // optics. Edges are outside the padded text region.
                        let surface = if active && enabled {
                            surface
                        } else {
                            over(rgba(255, 255, 255, 23), surface)
                        };
                        let minimum = if enabled { 4.5 } else { 3.0 };
                        for text in [material.primary, material.secondary] {
                            assert!(
                                contrast(text, surface) >= minimum,
                                "active={active} enabled={enabled} contrast={}",
                                contrast(text, surface)
                            );
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn poster_text_scrims_remain_readable_over_bright_images() {
        for opacity in [0.82, 0.94] {
            let surface = over(alpha(SHADOW, opacity), rgba(255, 255, 255, 255));
            assert!(contrast(TEXT_PRIMARY, surface) >= 4.5);
            assert!(contrast(TEXT_SECONDARY, surface) >= 4.5);
        }
    }
}
