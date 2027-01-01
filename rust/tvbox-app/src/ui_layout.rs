//! Shared render/input geometry in the legacy 1280 x 720 design coordinate
//! system (the original manifest's AutoSize dimensions). Hit testing must use
//! the same rectangles as painting, never a second generic menu grid.
use crate::ui_form::FormKind;
use crate::ui_scene::{CardStyle, SceneKind, UiScene};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UiRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl UiRect {
    pub fn contains(self, x: f32, y: f32) -> bool {
        x.is_finite()
            && y.is_finite()
            && x >= self.x
            && y >= self.y
            && x < self.x + self.w
            && y < self.y + self.h
    }
    pub fn inset(self, n: f32) -> Self {
        Self {
            x: self.x + n,
            y: self.y + n,
            w: (self.w - n * 2.0).max(0.0),
            h: (self.h - n * 2.0).max(0.0),
        }
    }
}
/// Framework window/layout pixels, never the decoder's output-buffer size.
/// The original design coordinates are mapped into the content area with one
/// uniform scale. This preserves the 1280 x 720 proportions from the parity
/// reference on wide, narrow, and cutout displays. Any spare pixels become
/// symmetric letterboxing inside the safe content rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiViewport {
    pub width: u32,
    pub height: u32,
    pub content: UiRect,
}
impl UiViewport {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            content: UiRect {
                x: 0.0,
                y: 0.0,
                w: width as f32,
                h: height as f32,
            },
        }
    }
    pub fn with_content(mut self, content: Option<UiRect>) -> Self {
        if let Some(rect) = content {
            if [rect.x, rect.y, rect.w, rect.h]
                .iter()
                .all(|n| n.is_finite())
            {
                let left = rect.x.clamp(0.0, self.width as f32);
                let top = rect.y.clamp(0.0, self.height as f32);
                let right = (rect.x + rect.w).clamp(left, self.width as f32);
                let bottom = (rect.y + rect.h).clamp(top, self.height as f32);
                self.content = UiRect {
                    x: left,
                    y: top,
                    w: right - left,
                    h: bottom - top,
                };
            }
        }
        self
    }
    pub fn scale(self) -> f32 {
        let scale_x = self.content.w / 1280.0;
        let scale_y = self.content.h / 720.0;
        scale_x.min(scale_y).max(0.0)
    }
    pub fn design_rect(self, x: f32, y: f32, w: f32, h: f32) -> UiRect {
        let scale = self.scale();
        let origin_x = self.content.x + (self.content.w - 1280.0 * scale).max(0.0) * 0.5;
        let origin_y = self.content.y + (self.content.h - 720.0 * scale).max(0.0) * 0.5;
        UiRect {
            x: origin_x + x * scale,
            y: origin_y + y * scale,
            w: w * scale,
            h: h * scale,
        }
    }
    /// Apply the exact SurfaceControl raster-to-window mapping, including its
    /// integer-rounded dimensions. Drawing and input both use this viewport.
    pub fn mapped_to(self, width: u32, height: u32) -> Self {
        if self.width == 0 || self.height == 0 {
            return Self::new(0, 0);
        }
        let sx = width as f32 / self.width as f32;
        let sy = height as f32 / self.height as f32;
        Self {
            width,
            height,
            content: UiRect {
                x: self.content.x * sx,
                y: self.content.y * sy,
                w: self.content.w * sx,
                h: self.content.h * sy,
            },
        }
    }
    pub fn point_to(self, width: u32, height: u32, x: f32, y: f32) -> Option<(f32, f32)> {
        if self.width == 0
            || self.height == 0
            || width == 0
            || height == 0
            || !self.content.contains(x, y)
        {
            return None;
        }
        Some((
            x * width as f32 / self.width as f32,
            y * height as f32 / self.height as f32,
        ))
    }
}

pub struct UiLayout {
    pub scale: f32,
    pub width: f32,
    pub height: f32,
    rects: Vec<Option<UiRect>>,
}
fn label_width(label: &str, font: f32) -> f32 {
    label
        .chars()
        .map(|c| if c.is_ascii() { font * 0.55 } else { font })
        .sum()
}
impl UiLayout {
    pub fn new(width: u32, height: u32, scene: &UiScene) -> Self {
        Self::for_viewport(UiViewport::new(width, height), scene)
    }
    pub fn for_viewport(viewport: UiViewport, scene: &UiScene) -> Self {
        let scale = viewport.scale();
        let mut layout = Self {
            scale,
            width: viewport.width as f32,
            height: viewport.height as f32,
            rects: vec![None; scene.items.len()],
        };
        if scale <= 0.0 {
            return layout;
        }
        let mut counts = std::collections::HashMap::<CardStyle, usize>::new();
        let mut tab_x = 48.0;
        let mut flag_x = 56.0;
        let mut range_x = 56.0;
        let quick_count = match scene.kind {
            SceneKind::Home { quick_count, .. } => quick_count,
            _ => 0,
        };
        for (index, card) in scene.items.iter().enumerate() {
            let number = counts.entry(card.style).or_default();
            let n = *number;
            *number += 1;
            let rect = match &scene.kind {
                SceneKind::Home {
                    recommendation_grid,
                    ..
                } => match card.style {
                    CardStyle::HeaderAction => UiRect {
                        // The text renderer keeps an 8px inset for ordinary
                        // labels. Start the non-focusable tvName card at 68px
                        // so the visible glyph begins at the XML padding edge
                        // x=76px inside the top bar.
                        x: 68.0,
                        y: 20.0,
                        w: 600.0,
                        h: 70.0,
                    },
                    CardStyle::Tab => {
                        let w = (label_width(&card.title, 22.0) + 72.0).clamp(112.0, 280.0);
                        let r = UiRect {
                            x: tab_x,
                            y: 104.0,
                            w,
                            h: 64.0,
                        };
                        tab_x += w + 26.0;
                        r
                    }
                    CardStyle::FilterAction => {
                        let w = (label_width(&card.title, 20.0) + 64.0).clamp(132.0, 300.0);
                        let r = UiRect {
                            // Filter choices continue the same horizontal
                            // category rail. This keeps them out of the
                            // poster waterfall while retaining touch/DPAD
                            // activation for the selected filter request.
                            x: tab_x,
                            y: 104.0,
                            w,
                            h: 64.0,
                        };
                        tab_x += w + 26.0;
                        r
                    }
                    CardStyle::HomeAction => UiRect {
                        x: 34.0 + n as f32 * (1280.0 - 56.0) / 7.0,
                        y: 184.0,
                        w: (1280.0 - 56.0) / 7.0 - 12.0,
                        h: 90.0,
                    },
                    _ => {
                        let column = if *recommendation_grid { n % 5 } else { n };
                        let row = if *recommendation_grid { n / 5 } else { 0 };
                        UiRect {
                            x: 52.0 + column as f32 * 240.4,
                            y: (if quick_count > 0 { 296.0 } else { 190.0 }) + row as f32 * 302.0,
                            w: 214.0,
                            h: 280.0,
                        }
                    }
                },
                SceneKind::Detail(header) => match card.style {
                    CardStyle::DetailAction => UiRect {
                        // Original detailActionsRow starts after the 520px
                        // poster plus its 24px end margin. Four equal weight
                        // buttons fill the remaining 616px metadata column
                        // with three 10px gaps.
                        x: 604.0 + n as f32 * 146.5,
                        y: 308.0,
                        w: 146.5,
                        h: 52.0,
                    },
                    CardStyle::Tab => {
                        let w = (label_width(&card.title, 20.0) + 32.0).clamp(84.0, 230.0);
                        let r = UiRect {
                            x: flag_x,
                            y: 414.0,
                            w,
                            h: 50.0,
                        };
                        flag_x += w + 10.0;
                        r
                    }
                    CardStyle::EpisodeGroup => {
                        let w = (label_width(&card.title, 20.0) + 32.0).clamp(90.0, 150.0);
                        let r = UiRect {
                            x: range_x,
                            y: 476.0,
                            w,
                            h: 46.0,
                        };
                        range_x += w + 10.0;
                        r
                    }
                    _ => {
                        let columns = scene.columns.clamp(2, 6);
                        let w = (1168.0 - (columns - 1) as f32 * 10.0) / columns as f32;
                        UiRect {
                            x: 56.0 + (n % columns) as f32 * (w + 10.0),
                            y: (if header.group_labels.is_empty() {
                                478.0
                            } else {
                                536.0
                            }) + (n / columns) as f32 * 58.0,
                            w,
                            h: 46.0,
                        }
                    }
                },
                SceneKind::Search { .. } => match card.style {
                    CardStyle::SearchSource => UiRect {
                        x: 60.0,
                        y: 48.0,
                        w: 372.0,
                        h: 28.0,
                    },
                    CardStyle::SearchInput => UiRect {
                        x: 60.0,
                        y: 86.0,
                        w: 372.0,
                        h: 50.0,
                    },
                    CardStyle::SearchAction => UiRect {
                        // Keep all three actions inside the left search pane.
                        // The previous 181px cards placed the third action
                        // across the hot-word pane on 16:9 and wider screens.
                        x: 60.0 + n as f32 * 121.0,
                        y: 146.0,
                        w: 115.0,
                        h: 50.0,
                    },
                    CardStyle::KeyCap if n < 2 => UiRect {
                        x: 60.0 + n as f32 * 191.0,
                        y: 206.0,
                        w: 181.0,
                        h: 48.0,
                    },
                    CardStyle::KeyCap => UiRect {
                        x: 60.0 + ((n - 2) % 6) as f32 * 63.0,
                        y: 266.0 + ((n - 2) / 6) as f32 * 50.0,
                        w: 57.0,
                        h: 44.0,
                    },
                    CardStyle::SearchWord => UiRect {
                        x: 484.0,
                        y: 44.0 + n as f32 * 50.0,
                        w: 184.0,
                        h: 42.0,
                    },
                    _ => UiRect {
                        x: 716.0 + (n % 3) as f32 * 172.0,
                        y: 74.0 + (n / 3) as f32 * 256.0,
                        w: 162.0,
                        h: 238.0,
                    },
                },
                SceneKind::Settings { .. } => match card.style {
                    CardStyle::SettingCategory => UiRect {
                        // activity_setting.xml places the menu inside the
                        // 24px panel inset, with the adapter's 4px top margin
                        // and 64px item height.
                        x: 60.0,
                        y: 157.0 + n as f32 * 88.0,
                        w: 222.0,
                        h: 64.0,
                    },
                    _ => UiRect {
                        x: 326.0 + (n % 2) as f32 * 454.0,
                        y: 166.0 + (n / 2) as f32 * 106.0,
                        w: 430.0,
                        h: 90.0,
                    },
                },
                SceneKind::Live { drawer_visible, .. } => {
                    if !drawer_visible {
                        continue;
                    }
                    match card.style {
                        CardStyle::LiveGroup => UiRect {
                            x: 48.0,
                            y: 172.0 + n as f32 * 50.0,
                            w: 220.0,
                            h: 50.0,
                        },
                        _ => {
                            // Channels and the live settings controls use
                            // different card styles but share one right hand
                            // rail. Count that rail globally so appending a
                            // setting cannot overlap the first channel row.
                            let row = scene.items[..index]
                                .iter()
                                .filter(|entry| entry.style != CardStyle::LiveGroup)
                                .count();
                            UiRect {
                                x: 278.0,
                                y: 172.0 + row as f32 * 50.0,
                                w: 340.0,
                                h: 50.0,
                            }
                        }
                    }
                }
                SceneKind::Player(_) => UiRect {
                    x: 40.0 + n as f32 * 120.0,
                    y: 634.0,
                    w: 110.0,
                    h: 52.0,
                },
                SceneKind::Dialog { .. } => UiRect {
                    x: 540.0 + n as f32 * 180.0,
                    y: 536.0,
                    w: 160.0,
                    h: 52.0,
                },
                SceneKind::AddressHistory(_) => match card.style {
                    CardStyle::AddressHistoryValue => UiRect {
                        x: 310.0,
                        y: 180.0 + n as f32 * 58.0,
                        w: 590.0,
                        h: 48.0,
                    },
                    CardStyle::AddressHistoryDelete => UiRect {
                        x: 912.0,
                        y: 180.0 + n as f32 * 58.0,
                        w: 56.0,
                        h: 48.0,
                    },
                    CardStyle::AddressHistoryClose => UiRect {
                        x: 540.0,
                        y: 556.0,
                        w: 200.0,
                        h: 48.0,
                    },
                    _ => continue,
                },
                SceneKind::WebDav(_) => match card.style {
                    CardStyle::DavBack => UiRect {
                        x: 40.0,
                        y: 28.0,
                        w: 100.0,
                        h: 64.0,
                    },
                    CardStyle::DavSettings => UiRect {
                        x: 1010.0,
                        y: 28.0,
                        w: 110.0,
                        h: 64.0,
                    },
                    CardStyle::DavRefresh => UiRect {
                        x: 1130.0,
                        y: 28.0,
                        w: 110.0,
                        h: 64.0,
                    },
                    CardStyle::DavEntry => UiRect {
                        x: 40.0,
                        y: 182.0 + n as f32 * 84.0,
                        w: 1200.0,
                        h: 76.0,
                    },
                    _ => continue,
                },
                SceneKind::Form(form) => match card.style {
                    CardStyle::FormField => UiRect {
                        x: if form.kind == FormKind::Subscription {
                            610.0
                        } else {
                            406.0
                        },
                        y: if form.editing {
                            144.0 + n as f32 * 56.0
                        } else {
                            292.0 + n as f32 * 68.0
                        },
                        w: if form.kind == FormKind::Subscription {
                            370.0
                        } else {
                            610.0
                        },
                        h: 48.0,
                    },
                    CardStyle::FormConfirm if form.kind == FormKind::Subscription => UiRect {
                        x: 994.0,
                        y: if form.editing {
                            144.0 + n as f32 * 56.0
                        } else {
                            292.0 + n as f32 * 68.0
                        },
                        w: 98.0,
                        h: 48.0,
                    },
                    CardStyle::FormConfirm => UiRect {
                        x: 766.0,
                        y: if form.editing { 322.0 } else { 528.0 },
                        w: 126.0,
                        h: 48.0,
                    },
                    CardStyle::FormHistory => UiRect {
                        x: 766.0,
                        y: if form.editing { 322.0 } else { 528.0 },
                        w: 126.0,
                        h: 48.0,
                    },
                    CardStyle::FormToolbar => UiRect {
                        x: 920.0,
                        y: if form.editing { 322.0 } else { 528.0 },
                        w: 126.0,
                        h: 48.0,
                    },
                    // The controller keeps these three controls while paging
                    // at most 30 characters below them (six columns, five rows).
                    // Each wide control spans two character columns and their gap.
                    CardStyle::KeyCap if n < 3 => UiRect {
                        x: 166.0 + n as f32 * 300.0,
                        y: 382.0,
                        w: 286.0,
                        h: 44.0,
                    },
                    CardStyle::KeyCap => UiRect {
                        x: 166.0 + ((n - 3) % 6) as f32 * 150.0,
                        y: 438.0 + ((n - 3) / 6) as f32 * 48.0,
                        w: 136.0,
                        h: 40.0,
                    },
                    _ => continue,
                },
                SceneKind::Grid => {
                    let columns = scene.columns.clamp(1, 8);
                    let poster = card.style == CardStyle::Poster;
                    let gap = if poster { 26.0 } else { 20.0 };
                    let left = if poster { 52.0 } else { 40.0 };
                    let w = ((1280.0 - left * 2.0) - (columns - 1) as f32 * gap) / columns as f32;
                    UiRect {
                        x: left + (n % columns) as f32 * (w + gap),
                        y: 126.0 + (n / columns) as f32 * (if poster { 326.0 } else { 176.0 }),
                        w,
                        h: if poster { 300.0 } else { 156.0 },
                    }
                }
            };
            // A horizontal rail may contain more items than fit on screen.
            // The controller windows each rail around its focus; never expose a
            // clipped/offscreen item to touch hit testing.
            if rect.x + rect.w > 1260.0 || rect.y + rect.h > 704.0 {
                continue;
            }
            layout.rects[index] = Some(viewport.design_rect(rect.x, rect.y, rect.w, rect.h));
        }
        layout
    }
    pub fn rect(&self, index: usize) -> Option<UiRect> {
        self.rects.get(index).copied().flatten()
    }
    pub fn hit_test(&self, x: f32, y: f32) -> Option<usize> {
        self.rects
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, rect)| rect.filter(|r| r.contains(x, y)).map(|_| index))
    }
    pub fn directional(&self, focus: usize, code: i32) -> Option<usize> {
        let from = self.rect(focus)?;
        let fx = from.x + from.w * 0.5;
        let fy = from.y + from.h * 0.5;
        self.rects
            .iter()
            .enumerate()
            .filter_map(|(index, rect)| {
                if index == focus {
                    return None;
                }
                let r = (*rect)?;
                let dx = r.x + r.w * 0.5 - fx;
                let dy = r.y + r.h * 0.5 - fy;
                let (primary, perpendicular, beam) = match code {
                    19 => (-dy, dx.abs(), r.x < from.x + from.w && from.x < r.x + r.w),
                    20 => (dy, dx.abs(), r.x < from.x + from.w && from.x < r.x + r.w),
                    21 => (-dx, dy.abs(), r.y < from.y + from.h && from.y < r.y + r.h),
                    22 => (dx, dy.abs(), r.y < from.y + from.h && from.y < r.y + r.h),
                    _ => return None,
                };
                if primary <= 0.01 {
                    return None;
                }
                let score = primary * primary * 13.0
                    + perpendicular * perpendicular
                    + if beam {
                        0.0
                    } else {
                        self.width * self.height * 16.0
                    };
                Some((index, score))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(index, _)| index)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_scene::{FormField, FormScene, UiCard};
    use std::sync::Arc;

    const FORM_TEST_CHARACTERS: &str = "abcdefghijklmnopqrstuvwxyz0123";

    fn form_scene(kind: FormKind, editing: bool, characters: &str) -> UiScene {
        assert!(characters.chars().count() <= 30);
        assert!(editing || characters.is_empty());
        // Render-only, fictional values; the password DTO contains only a mask.
        let fields = (0..kind.fields().len())
            .map(|index| {
                let masked = kind == FormKind::WebDav && index == 2;
                FormField {
                    label: format!("测试字段 {}", index + 1),
                    hint: "虚构字段示例".into(),
                    value: if masked {
                        "••••".into()
                    } else {
                        format!("sample-{}", index + 1)
                    },
                    masked,
                }
            })
            .collect::<Vec<_>>();
        let mut items = fields
            .iter()
            .map(|field| UiCard::glass(field.label.clone(), "").styled(CardStyle::FormField))
            .collect::<Vec<_>>();
        let confirm_count = if kind == FormKind::Subscription { 2 } else { 1 };
        for _ in 0..confirm_count {
            items.push(
                UiCard::glass(
                    if kind == FormKind::Subscription {
                        "确定"
                    } else {
                        "保存"
                    },
                    "",
                )
                .styled(CardStyle::FormConfirm),
            );
        }
        items.push(UiCard::glass("取消", "").styled(CardStyle::FormToolbar));
        if editing {
            items.extend(
                ["输入完成", "删除", "清空"]
                    .into_iter()
                    .map(|title| UiCard::glass(title, "").styled(CardStyle::KeyCap)),
            );
            items.extend(characters.chars().map(|character| {
                UiCard::glass(character.to_string(), "").styled(CardStyle::KeyCap)
            }));
        }
        let mut scene = UiScene::notice(1, kind.title(), "虚构测试状态");
        scene.kind = SceneKind::Form(FormScene {
            kind,
            fields,
            active_field: 0,
            editing,
            remote_address: String::new(),
        });
        scene.columns = 6;
        scene.items = items.into();
        assert!(scene.validate());
        scene
    }

    #[test]
    fn history_toolbar_preserves_form_controls_and_keyboard_separation() {
        for kind in [FormKind::Subscription, FormKind::WebDav] {
            for editing in [false, true] {
                let mut scene = form_scene(
                    kind,
                    editing,
                    if editing { FORM_TEST_CHARACTERS } else { "" },
                );
                if kind == FormKind::Subscription {
                    let mut items = scene.items.to_vec();
                    items.push(UiCard::glass("历史直播", "").styled(CardStyle::FormHistory));
                    scene.items = items.into();
                }
                for viewport in form_viewports() {
                    let layout = UiLayout::for_viewport(viewport, &scene);
                    for index in 0..scene.items.len() {
                        let a = layout.rect(index).unwrap();
                        assert_eq!(
                            layout.hit_test(a.x + a.w * 0.5, a.y + a.h * 0.5),
                            Some(index)
                        );
                        for other in index + 1..scene.items.len() {
                            let b = layout.rect(other).unwrap();
                            assert!(
                                a.x + a.w <= b.x
                                    || b.x + b.w <= a.x
                                    || a.y + a.h <= b.y
                                    || b.y + b.h <= a.y
                            );
                        }
                    }
                }
            }
        }
    }
    fn form_viewports() -> Vec<UiViewport> {
        [(400, 900), (1280, 720), (1920, 1080), (3840, 2160)]
            .into_iter()
            .flat_map(|(width, height)| {
                let viewport = UiViewport::new(width, height);
                [
                    viewport,
                    viewport.with_content(Some(UiRect {
                        x: 16.0,
                        y: 24.0,
                        w: width as f32 - 48.0,
                        h: height as f32 - 64.0,
                    })),
                ]
            })
            .collect()
    }

    fn form_indices(scene: &UiScene, style: CardStyle) -> Vec<usize> {
        scene
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, card)| (card.style == style).then_some(index))
            .collect()
    }

    fn assert_contained(rect: UiRect, bounds: UiRect) {
        assert!(rect.w > 0.0 && rect.h > 0.0);
        assert!(
            rect.x >= bounds.x - 0.01 && rect.y >= bounds.y - 0.01,
            "{rect:?} starts outside {bounds:?}"
        );
        assert!(
            rect.x + rect.w <= bounds.x + bounds.w + 0.01
                && rect.y + rect.h <= bounds.y + bounds.h + 0.01,
            "{rect:?} ends outside {bounds:?}"
        );
    }

    fn overlaps(a: UiRect, b: UiRect) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    #[test]
    fn legacy_home_uses_seven_actions_and_1280_design_units() {
        let mut scene = UiScene::notice(1, "影视仓", "");
        scene.kind = SceneKind::Home {
            tabs: vec!["主页".into()],
            active_tab: 0,
            source_name: String::new(),
            clock_text: String::new(),
            quick_count: 7,
            recommendation_grid: false,
        };
        scene.items = Arc::from(
            (0..7)
                .map(|_| UiCard::glass("历史", "").styled(CardStyle::HomeAction))
                .collect::<Vec<_>>(),
        );
        for (w, h) in [(1280, 720), (1920, 1080), (3840, 2160)] {
            let layout = UiLayout::new(w, h, &scene);
            for index in 0..7 {
                let r = layout.rect(index).unwrap();
                assert_eq!(
                    layout.hit_test(r.x + r.w * 0.5, r.y + r.h * 0.5),
                    Some(index)
                );
                assert!((r.y / layout.scale - 184.0).abs() < 0.01);
            }
        }
    }
    #[test]
    fn arbitrary_window_ratios_fit_the_legacy_design_inside_the_content_area() {
        let scene = crate::ui::UiController::new().scene();
        for (width, height) in [
            (1, 1),
            (320, 180),
            (640, 480),
            (800, 600),
            (1280, 800),
            (1920, 1200),
            (2560, 1080),
            (3440, 1440),
            (3840, 2160),
            (4096, 2160),
            (7680, 4320),
            (1080, 1920),
            (400, 900),
            (1920, 400),
            (2777, 1357),
        ] {
            let inset = (width.min(height) as f32 * 0.025).min(40.0);
            let viewport = UiViewport::new(width, height).with_content(Some(UiRect {
                x: inset,
                y: inset,
                w: width as f32 - inset * 2.0,
                h: height as f32 - inset * 2.0,
            }));
            let layout = UiLayout::for_viewport(viewport, &scene);
            for index in 0..scene.items.len() {
                let Some(rect) = layout.rect(index) else {
                    continue;
                };
                assert!(rect.w > 0.0 && rect.h > 0.0);
                assert!(rect.x >= inset - 0.01 && rect.y >= inset - 0.01);
                assert!(rect.x + rect.w <= width as f32 - inset + 0.01);
                assert!(rect.y + rect.h <= height as f32 - inset + 0.01);
                assert_eq!(
                    layout.hit_test(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5),
                    Some(index)
                );
            }
            let square = viewport.design_rect(100.0, 100.0, 40.0, 40.0);
            assert!((square.w - square.h).abs() < 0.01);
            assert!((square.w - 40.0 * viewport.scale()).abs() < 0.01);
        }
    }
    #[test]
    fn content_bounds_are_clipped_and_empty_windows_have_no_hit_targets() {
        let viewport = UiViewport::new(1920, 1080).with_content(Some(UiRect {
            x: -20.0,
            y: 30.0,
            w: 2000.0,
            h: 1200.0,
        }));
        assert_eq!(
            viewport.content,
            UiRect {
                x: 0.0,
                y: 30.0,
                w: 1920.0,
                h: 1050.0
            }
        );
        assert!(viewport.point_to(1920, 1080, 10.0, 29.0).is_none());
        assert!(viewport.point_to(1920, 1080, f32::NAN, 100.0).is_none());
        let scene = crate::ui::UiController::new().scene();
        for viewport in [
            UiViewport::new(0, 1080),
            UiViewport::new(1920, 0),
            UiViewport::new(1920, 1080).with_content(Some(UiRect {
                x: 0.0,
                y: 0.0,
                w: 1920.0,
                h: 0.0,
            })),
        ] {
            let layout = UiLayout::for_viewport(viewport, &scene);
            assert!(layout.rect(scene.focus_index).is_none());
            assert!(layout.hit_test(0.0, 0.0).is_none());
        }
    }
    #[test]
    fn search_keyboard_has_original_six_columns_and_two_wide_keys() {
        let mut scene = UiScene::notice(1, "搜索", "");
        scene.kind = SceneKind::Search {
            keyword: String::new(),
            source_filter: String::new(),
            result_start: 38,
        };
        scene.items = Arc::from(
            (0..38)
                .map(|_| UiCard::glass("A", "").styled(CardStyle::KeyCap))
                .collect::<Vec<_>>(),
        );
        let layout = UiLayout::new(1280, 720, &scene);
        assert!(layout.rect(0).unwrap().w > layout.rect(2).unwrap().w * 3.0);
        assert_eq!(layout.rect(2).unwrap().y, layout.rect(7).unwrap().y);
        assert_eq!(layout.rect(8).unwrap().y, layout.rect(2).unwrap().y + 50.0);
        assert_eq!(layout.directional(2, 20), Some(8));
        assert_eq!(layout.hit_test(f32::NAN, 0.0), None);
    }

    #[test]
    fn search_actions_stay_inside_the_left_panel() {
        let mut scene = UiScene::notice(1, "搜索", "");
        scene.kind = SceneKind::Search {
            keyword: String::new(),
            source_filter: String::new(),
            result_start: 0,
        };
        scene.items = Arc::from(
            ["搜索", "清空", "刷新"]
                .into_iter()
                .map(|title| UiCard::glass(title, "").styled(CardStyle::SearchAction))
                .collect::<Vec<_>>(),
        );
        let layout = UiLayout::new(1280, 720, &scene);
        let panel_right = 456.0;
        for index in 0..3 {
            let rect = layout.rect(index).unwrap();
            assert!(rect.x + rect.w <= panel_right);
            if index > 0 {
                let previous = layout.rect(index - 1).unwrap();
                assert!(previous.x + previous.w <= rect.x);
            }
        }
    }

    #[test]
    fn form_fields_and_confirmations_keep_the_original_geometry() {
        for kind in [FormKind::Subscription, FormKind::WebDav] {
            for editing in [false, true] {
                let scene = form_scene(kind, editing, "");
                let layout = UiLayout::new(1280, 720, &scene);
                let fields = form_indices(&scene, CardStyle::FormField);
                let confirms = form_indices(&scene, CardStyle::FormConfirm);
                let toolbar = form_indices(&scene, CardStyle::FormToolbar);
                let row_y = if editing { 144.0 } else { 292.0 };
                let row_step = if editing { 56.0 } else { 68.0 };
                let action_y = if editing { 322.0 } else { 528.0 };
                assert_eq!(fields.len(), kind.fields().len());
                for (number, index) in fields.iter().enumerate() {
                    assert_eq!(
                        layout.rect(*index),
                        Some(UiRect {
                            x: if kind == FormKind::Subscription {
                                610.0
                            } else {
                                406.0
                            },
                            y: row_y + number as f32 * row_step,
                            w: if kind == FormKind::Subscription {
                                370.0
                            } else {
                                610.0
                            },
                            h: 48.0,
                        })
                    );
                }
                if kind == FormKind::Subscription {
                    assert_eq!(confirms.len(), 2);
                    for (number, index) in confirms.iter().enumerate() {
                        assert_eq!(scene.items[*index].title, "确定");
                        assert_eq!(
                            layout.rect(*index),
                            Some(UiRect {
                                x: 994.0,
                                y: row_y + number as f32 * row_step,
                                w: 98.0,
                                h: 48.0,
                            })
                        );
                    }
                } else {
                    assert_eq!(confirms.len(), 1);
                    assert_eq!(scene.items[confirms[0]].title, "保存");
                    assert_eq!(
                        layout.rect(confirms[0]),
                        Some(UiRect {
                            x: 766.0,
                            y: action_y,
                            w: 126.0,
                            h: 48.0,
                        })
                    );
                }
                assert_eq!(toolbar.len(), 1);
                assert_eq!(
                    layout.rect(toolbar[0]),
                    Some(UiRect {
                        x: 920.0,
                        y: action_y,
                        w: 126.0,
                        h: 48.0,
                    })
                );
                assert_eq!(
                    form_indices(&scene, CardStyle::KeyCap).len(),
                    if editing { 3 } else { 0 }
                );
            }
        }
    }

    #[test]
    fn editing_forms_have_three_wide_controls_and_a_six_by_five_character_grid() {
        for kind in [FormKind::Subscription, FormKind::WebDav] {
            let scene = form_scene(kind, true, FORM_TEST_CHARACTERS);
            let layout = UiLayout::new(1280, 720, &scene);
            let keys = form_indices(&scene, CardStyle::KeyCap);
            assert_eq!(keys.len(), 33);
            for (number, title) in ["输入完成", "删除", "清空"].iter().enumerate() {
                assert_eq!(scene.items[keys[number]].title.as_str(), *title);
                let wide = layout.rect(keys[number]).unwrap();
                assert_eq!(
                    wide,
                    UiRect {
                        x: 166.0 + number as f32 * 300.0,
                        y: 382.0,
                        w: 286.0,
                        h: 44.0,
                    }
                );
                let left = layout.rect(keys[3 + number * 2]).unwrap();
                let right = layout.rect(keys[4 + number * 2]).unwrap();
                assert_eq!(wide.x, left.x);
                assert_eq!(wide.x + wide.w, right.x + right.w);
                assert!(wide.w > left.w * 2.0);
            }
            for number in 0..30 {
                assert_eq!(
                    layout.rect(keys[3 + number]),
                    Some(UiRect {
                        x: 166.0 + (number % 6) as f32 * 150.0,
                        y: 438.0 + (number / 6) as f32 * 48.0,
                        w: 136.0,
                        h: 40.0,
                    })
                );
            }
        }
    }

    #[test]
    fn form_controls_and_focus_are_visible_and_disjoint_in_every_viewport_and_page() {
        for kind in [FormKind::Subscription, FormKind::WebDav] {
            for editing in [false, true] {
                let max_characters = if editing { 30 } else { 0 };
                for character_count in 0..=max_characters {
                    let characters = FORM_TEST_CHARACTERS
                        .chars()
                        .take(character_count)
                        .collect::<String>();
                    let mut scene = form_scene(kind, editing, &characters);
                    scene.focus_index = scene.items.len() - 1;
                    for viewport in form_viewports() {
                        let layout = UiLayout::for_viewport(viewport, &scene);
                        let visible = viewport.design_rect(0.0, 0.0, 1260.0, 704.0);
                        let modal = viewport.design_rect(
                            130.0,
                            94.0,
                            1020.0,
                            if editing { 596.0 } else { 496.0 },
                        );
                        assert!(layout.rect(scene.focus_index).is_some(),
                            "focused control clipped: {kind:?}, editing={editing}, characters={character_count}, {viewport:?}");
                        for index in 0..scene.items.len() {
                            let rect = layout.rect(index).unwrap_or_else(|| panic!(
                                "control {index} clipped: {kind:?}, editing={editing}, characters={character_count}, {viewport:?}"));
                            assert_contained(rect, visible);
                            assert_contained(rect, modal);
                            assert_contained(rect, viewport.content);
                            for previous in 0..index {
                                assert!(!overlaps(rect, layout.rect(previous).unwrap()),
                                    "controls {previous} and {index} overlap: {kind:?}, editing={editing}, characters={character_count}, {viewport:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn form_hit_testing_matches_all_controls_with_letterboxing_and_content_insets() {
        for kind in [FormKind::Subscription, FormKind::WebDav] {
            for editing in [false, true] {
                let max_characters = if editing { 30 } else { 0 };
                for character_count in 0..=max_characters {
                    let characters = FORM_TEST_CHARACTERS
                        .chars()
                        .take(character_count)
                        .collect::<String>();
                    let scene = form_scene(kind, editing, &characters);
                    for viewport in form_viewports() {
                        let layout = UiLayout::for_viewport(viewport, &scene);
                        for index in 0..scene.items.len() {
                            let rect = layout.rect(index).unwrap();
                            let inset = layout.scale * 0.5;
                            for (x, y) in [
                                (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5),
                                (rect.x + inset, rect.y + inset),
                                (rect.x + rect.w - inset, rect.y + inset),
                                (rect.x + inset, rect.y + rect.h - inset),
                                (rect.x + rect.w - inset, rect.y + rect.h - inset),
                            ] {
                                assert_eq!(layout.hit_test(x, y), Some(index),
                                    "wrong hit for {index}: {kind:?}, editing={editing}, characters={character_count}, {viewport:?}");
                            }
                            assert_eq!(
                                layout.hit_test(rect.x + rect.w, rect.y + rect.h * 0.5),
                                None
                            );
                            assert_eq!(
                                layout.hit_test(rect.x + rect.w * 0.5, rect.y + rect.h),
                                None
                            );
                        }
                        assert_eq!(
                            layout.hit_test(viewport.content.x, viewport.content.y),
                            None
                        );
                        assert_eq!(layout.hit_test(f32::NAN, viewport.content.y), None);
                        assert_eq!(layout.hit_test(viewport.content.x, f32::INFINITY), None);
                    }
                }
            }
        }
    }

    #[test]
    fn form_directional_navigation_reaches_fields_actions_and_every_keyboard_page_control() {
        for kind in [FormKind::Subscription, FormKind::WebDav] {
            for editing in [false, true] {
                let page_sizes: &[usize] = if editing { &[0, 1, 7, 29, 30] } else { &[0] };
                for &character_count in page_sizes {
                    let characters = FORM_TEST_CHARACTERS
                        .chars()
                        .take(character_count)
                        .collect::<String>();
                    let scene = form_scene(kind, editing, &characters);
                    let fields = form_indices(&scene, CardStyle::FormField);
                    let confirms = form_indices(&scene, CardStyle::FormConfirm);
                    let cancel = form_indices(&scene, CardStyle::FormToolbar)[0];
                    let keys = form_indices(&scene, CardStyle::KeyCap);
                    for viewport in form_viewports() {
                        let layout = UiLayout::for_viewport(viewport, &scene);
                        for number in 1..fields.len() {
                            assert_eq!(
                                layout.directional(fields[number], 19),
                                Some(fields[number - 1])
                            );
                            assert_eq!(
                                layout.directional(fields[number - 1], 20),
                                Some(fields[number])
                            );
                        }
                        if kind == FormKind::Subscription {
                            for number in 0..2 {
                                assert_eq!(
                                    layout.directional(fields[number], 22),
                                    Some(confirms[number])
                                );
                                assert_eq!(
                                    layout.directional(confirms[number], 21),
                                    Some(fields[number])
                                );
                            }
                        } else {
                            assert_eq!(
                                layout.directional(*fields.last().unwrap(), 20),
                                Some(confirms[0])
                            );
                            assert_eq!(layout.directional(confirms[0], 22), Some(cancel));
                            assert_eq!(layout.directional(cancel, 21), Some(confirms[0]));
                        }
                        if editing {
                            for number in 1..3 {
                                assert_eq!(
                                    layout.directional(keys[number], 21),
                                    Some(keys[number - 1])
                                );
                                assert_eq!(
                                    layout.directional(keys[number - 1], 22),
                                    Some(keys[number])
                                );
                            }
                            let characters = &keys[3..];
                            for (number, &index) in characters.iter().enumerate() {
                                let column = number % 6;
                                let row = number / 6;
                                let up = if row == 0 {
                                    keys[column / 2]
                                } else {
                                    characters[number - 6]
                                };
                                assert_eq!(layout.directional(index, 19), Some(up));
                                if row < (characters.len() - 1) / 6 {
                                    assert_eq!(
                                        layout.directional(index, 20),
                                        Some(characters[(number + 6).min(characters.len() - 1)])
                                    );
                                } else {
                                    assert_eq!(layout.directional(index, 20), None);
                                }
                                if column > 0 {
                                    assert_eq!(
                                        layout.directional(index, 21),
                                        Some(characters[number - 1])
                                    );
                                }
                                if column < 5 && number + 1 < characters.len() {
                                    assert_eq!(
                                        layout.directional(index, 22),
                                        Some(characters[number + 1])
                                    );
                                }
                            }
                            for number in 0..3 {
                                let first = number * 2;
                                if first < characters.len() {
                                    let down = layout.directional(keys[number], 20).unwrap();
                                    assert!(characters[first..(first + 2).min(characters.len())]
                                        .contains(&down));
                                } else if characters.is_empty() {
                                    assert_eq!(layout.directional(keys[number], 20), None);
                                }
                            }
                        }
                        for index in 0..scene.items.len() {
                            let from = layout.rect(index).unwrap();
                            let fx = from.x + from.w * 0.5;
                            let fy = from.y + from.h * 0.5;
                            for code in 19..=22 {
                                if let Some(next) = layout.directional(index, code) {
                                    assert_ne!(next, index);
                                    let target = layout.rect(next).unwrap();
                                    let dx = target.x + target.w * 0.5 - fx;
                                    let dy = target.y + target.h * 0.5 - fy;
                                    assert!(match code {
                                        19 => dy < 0.0,
                                        20 => dy > 0.0,
                                        21 => dx < 0.0,
                                        22 => dx > 0.0,
                                        _ => unreachable!(),
                                    });
                                }
                            }
                            assert_eq!(layout.directional(index, 0), None);
                        }
                        let mut visited = vec![false; scene.items.len()];
                        let mut pending = vec![scene.focus_index];
                        while let Some(index) = pending.pop() {
                            if visited[index] {
                                continue;
                            }
                            visited[index] = true;
                            pending.extend(
                                (19..=22).filter_map(|code| layout.directional(index, code)),
                            );
                        }
                        assert!(visited.iter().all(|visited| *visited),
                            "unreachable control: {kind:?}, editing={editing}, characters={character_count}, {viewport:?}");
                        assert_eq!(layout.directional(scene.items.len(), 20), None);
                    }
                }
            }
        }
    }
}
