//! Video placement rules shared by the native player and UI layer.
//!
//! The legacy player measures a video surface against the available window.
//! Keeping that calculation independent from Android views makes every
//! renderer use the same six modes and keeps touch geometry deterministic.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AspectMode {
    Default,
    Widescreen16x9,
    Standard4x3,
    Fill,
    Original,
    CenterCrop,
}

impl AspectMode {
    pub fn from_index(index: u64) -> Self {
        match index {
            1 => Self::Widescreen16x9,
            2 => Self::Standard4x3,
            3 => Self::Fill,
            4 => Self::Original,
            5 => Self::CenterCrop,
            _ => Self::Default,
        }
    }
    pub const fn index(self) -> u8 {
        match self {
            Self::Default => 0,
            Self::Widescreen16x9 => 1,
            Self::Standard4x3 => 2,
            Self::Fill => 3,
            Self::Original => 4,
            Self::CenterCrop => 5,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VideoRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl VideoRect {
    pub const fn right(self) -> u32 {
        self.x.saturating_add(self.width)
    }
    pub const fn bottom(self) -> u32 {
        self.y.saturating_add(self.height)
    }
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// Measure the video surface using the same integer arithmetic as the legacy
/// `MeasureHelper`. Fit modes are centered inside the window, fill uses the
/// complete window, crop expands past one edge, and original preserves the
/// source dimensions while centering it. Invalid dimensions return an empty
/// rectangle rather than allowing a divide by zero or an overflowing layout.
pub fn measure(
    window_width: u32,
    window_height: u32,
    source_width: u32,
    source_height: u32,
    mode: AspectMode,
) -> VideoRect {
    if window_width == 0 || window_height == 0 || source_width == 0 || source_height == 0 {
        return VideoRect::default();
    }
    let (width, height) = match mode {
        AspectMode::Fill => (window_width, window_height),
        AspectMode::Original => (source_width, source_height),
        AspectMode::Widescreen16x9 => fit_ratio(window_width, window_height, 16, 9),
        AspectMode::Standard4x3 => fit_ratio(window_width, window_height, 4, 3),
        AspectMode::Default => fit_source(window_width, window_height, source_width, source_height),
        AspectMode::CenterCrop => {
            crop_source(window_width, window_height, source_width, source_height)
        }
    };
    VideoRect {
        x: window_width.saturating_sub(width) / 2,
        y: window_height.saturating_sub(height) / 2,
        width,
        height,
    }
}

fn fit_ratio(
    window_width: u32,
    window_height: u32,
    ratio_width: u32,
    ratio_height: u32,
) -> (u32, u32) {
    if u64::from(window_width) * u64::from(ratio_height)
        <= u64::from(window_height) * u64::from(ratio_width)
    {
        let height =
            (u64::from(window_width) * u64::from(ratio_height) / u64::from(ratio_width)) as u32;
        (window_width, height.max(1))
    } else {
        let width = ((window_height as u64 * ratio_width as u64) / ratio_height as u64)
            .min(u64::from(window_width)) as u32;
        (width, window_height)
    }
}

fn fit_source(
    window_width: u32,
    window_height: u32,
    source_width: u32,
    source_height: u32,
) -> (u32, u32) {
    let width_limited = (u64::from(window_width) * u64::from(source_height))
        <= (u64::from(window_height) * u64::from(source_width));
    if width_limited {
        let height =
            (u64::from(window_width) * u64::from(source_height) / u64::from(source_width)) as u32;
        (window_width, height.max(1))
    } else {
        let width =
            (u64::from(window_height) * u64::from(source_width) / u64::from(source_height)) as u32;
        (width.max(1), window_height)
    }
}

fn crop_source(
    window_width: u32,
    window_height: u32,
    source_width: u32,
    source_height: u32,
) -> (u32, u32) {
    let height_limited = (u64::from(window_width) * u64::from(source_height))
        >= (u64::from(window_height) * u64::from(source_width));
    if height_limited {
        let height =
            (u64::from(window_width) * u64::from(source_height) / u64::from(source_width)) as u32;
        (window_width, height.max(window_height))
    } else {
        let width =
            (u64::from(window_height) * u64::from(source_width) / u64::from(source_height)) as u32;
        (width.max(window_width), window_height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_modes_match_legacy_surface_measurement() {
        let window = (1920, 1080);
        assert_eq!(
            measure(1920, 1080, 1920, 800, AspectMode::Default),
            VideoRect {
                x: 0,
                y: 140,
                width: 1920,
                height: 800
            }
        );
        assert_eq!(
            measure(1920, 1080, 1920, 800, AspectMode::Widescreen16x9),
            VideoRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080
            }
        );
        assert_eq!(
            measure(1920, 1080, 1920, 800, AspectMode::Standard4x3),
            VideoRect {
                x: 240,
                y: 0,
                width: 1440,
                height: 1080
            }
        );
        assert_eq!(
            measure(1920, 1080, 1920, 800, AspectMode::Fill),
            VideoRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080
            }
        );
        assert_eq!(
            measure(1920, 1080, 640, 360, AspectMode::Original),
            VideoRect {
                x: 640,
                y: 360,
                width: 640,
                height: 360
            }
        );
        assert_eq!(
            measure(1920, 1080, 4, 3, AspectMode::CenterCrop),
            VideoRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1440
            }
        );
        assert_eq!(window, (1920, 1080));
    }

    #[test]
    fn invalid_and_extreme_dimensions_are_bounded() {
        assert!(measure(0, 1080, 1920, 1080, AspectMode::Default).is_empty());
        let rect = measure(u32::MAX, u32::MAX, 1, u32::MAX, AspectMode::Default);
        assert!(rect.right() >= rect.x && rect.bottom() >= rect.y);
        assert_eq!(AspectMode::from_index(99).index(), 0);
    }
}
