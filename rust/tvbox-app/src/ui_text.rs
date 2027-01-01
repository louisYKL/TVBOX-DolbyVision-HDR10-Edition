//! Bounded single-line button layout using actual cached glyph metrics. No
//! allocation, guessed Latin/CJK widths, text shaping claim or perpetual timer.

#[derive(Clone, Copy, Debug)]
pub(crate) struct GlyphMetrics {
    pub advance: f32,
    pub ascent: f32,
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct SingleLine<'a> {
    pub text: &'a str,
    pub ellipsis: bool,
    pub text_width: f32,
    pub width: f32,
    pub ascent: f32,
}
pub(crate) fn single_line<'a, E>(
    text: &'a str,
    available: f32,
    budget: usize,
    mut measure: impl FnMut(char) -> Result<GlyphMetrics, E>,
) -> Result<SingleLine<'a>, E> {
    let mut line = SingleLine {
        text: "",
        ellipsis: false,
        text_width: 0.0,
        width: 0.0,
        ascent: 0.0,
    };
    if !available.is_finite() || available <= 0.0 || budget == 0 {
        return Ok(line);
    }
    let limit = budget.min(512);
    let mut count = 0;
    let mut end = 0;
    let mut clipped = false;
    for (offset, character) in text.char_indices() {
        if count == limit || character == '\n' {
            clipped = true;
            break;
        }
        if character != '\r' {
            let glyph = measure(character)?;
            let advance = glyph.advance.max(0.0);
            if line.width + advance > available {
                clipped = true;
                break;
            }
            line.width += advance;
            line.ascent = line.ascent.max(glyph.ascent);
        }
        count += 1;
        end = offset + character.len_utf8();
    }
    if clipped {
        let ellipsis = measure('…')?;
        let width = ellipsis.advance.max(0.0);
        while end > 0 && (line.width + width > available || count >= limit) {
            let Some(character) = text[..end].chars().next_back() else {
                break;
            };
            if character != '\r' {
                line.width = (line.width - measure(character)?.advance.max(0.0)).max(0.0);
            }
            end -= character.len_utf8();
            count -= 1;
        }
        if line.width + width <= available {
            line.ellipsis = true;
            line.ascent = line.ascent.max(ellipsis.ascent);
            line.text_width = line.width;
            line.width += width;
        }
    }
    line.text = &text[..end];
    if !line.ellipsis {
        line.text_width = line.width;
    }
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn measure(character: char) -> Result<GlyphMetrics, ()> {
        Ok(GlyphMetrics {
            advance: match character {
                'W' => 15.0,
                'i' => 3.0,
                '…' => 8.0,
                _ => 20.0,
            },
            ascent: 18.0,
        })
    }
    #[test]
    fn wide_latin_and_cjk_use_real_advances_and_unicode_safe_ellipsis() {
        let text = "Wii中🎬";
        let line = single_line(text, 61.0, 512, measure).unwrap();
        assert_eq!(line.text, text);
        assert_eq!(line.width, 61.0);
        assert!(!line.ellipsis);
        let line = single_line(text, 40.0, 512, measure).unwrap();
        assert_eq!(line.text, "Wii");
        assert_eq!(line.text_width, 21.0);
        assert_eq!(line.width, 29.0);
        assert!(line.ellipsis);
        assert!(std::ptr::eq(line.text.as_ptr(), text.as_ptr()));
        let line = single_line("中🎬中", 48.0, 512, measure).unwrap();
        assert_eq!(line.text, "中🎬");
        assert_eq!(line.width, 48.0);
        assert!(line.ellipsis);
    }
    #[test]
    fn tiny_width_newlines_and_zero_budget_never_overflow_or_wrap() {
        for available in [0.0, 1.0, 7.0, f32::NAN, f32::INFINITY] {
            let line = single_line("中", available, 512, measure).unwrap();
            assert_eq!(line.text, "");
            assert_eq!(line.width, 0.0);
            assert!(!line.ellipsis);
        }
        let line = single_line("i\ri\n下一行", 100.0, 512, measure).unwrap();
        assert_eq!(line.text, "i\ri");
        assert_eq!(line.width, 14.0);
        assert!(line.ellipsis);
        let line = single_line("ignored", 100.0, 0, measure).unwrap();
        assert_eq!(line.text, "");
        assert!(!line.ellipsis);
    }
    #[test]
    fn measurement_and_truncation_stay_within_the_scene_glyph_budget() {
        let text = "i".repeat(65_536);
        let mut calls = 0;
        let line = single_line(&text, 1_000_000.0, 4096, |character| {
            calls += 1;
            measure(character)
        })
        .unwrap();
        assert_eq!(line.text.chars().count(), 511);
        assert!(line.ellipsis);
        assert!(calls <= 514);
        let line = single_line("iii", 100.0, 1, measure).unwrap();
        assert_eq!(line.text, "");
        assert!(line.ellipsis);
        assert_eq!(line.width, 8.0);
    }
}
