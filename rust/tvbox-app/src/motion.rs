//! Original Liquid Glass focus timing and finite press/release feedback.
//! Same-card repaints (posters, progress, clock) never restart transitions.
//! There is no global animation clock and no frame request after settling.

use crate::ui_scene::{CardStyle, UiScene};
use std::time::{Duration, Instant};

pub const FOCUS_DURATION: Duration = Duration::from_millis(420);
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusFrame {
    pub progress: f32,
    pub needs_frame: bool,
}
struct FocusKey {
    generation: u64,
    index: usize,
    title: String,
    style: CardStyle,
    started: Instant,
}
#[derive(Default)]
pub struct FocusMotion {
    key: Option<FocusKey>,
}
impl FocusMotion {
    pub fn sample(&mut self, scene: &UiScene, now: Instant) -> FocusFrame {
        let card = scene
            .items
            .get(scene.focus_index)
            .filter(|card| card.enabled && (!scene.overlay || scene.controls_visible));
        let Some(card) = card else {
            self.key = None;
            return FocusFrame {
                progress: 1.0,
                needs_frame: false,
            };
        };
        if self.key.as_ref().is_none_or(|key| {
            key.generation != scene.generation
                || key.index != scene.focus_index
                || key.title != card.title
                || key.style != card.style
        }) {
            self.key = Some(FocusKey {
                generation: scene.generation,
                index: scene.focus_index,
                title: card.title.clone(),
                style: card.style,
                started: now,
            });
        }
        let Some(key) = self.key.as_ref() else {
            return FocusFrame {
                progress: 1.0,
                needs_frame: false,
            };
        };
        let elapsed = now.saturating_duration_since(key.started);
        let phase = (elapsed.as_secs_f32() / FOCUS_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        let inverse = 1.0 - phase;
        FocusFrame {
            progress: 1.0 - inverse * inverse * inverse,
            needs_frame: elapsed < FOCUS_DURATION,
        }
    }
}

pub const PRESS_DURATION: Duration = Duration::from_millis(80);
pub const RELEASE_DURATION: Duration = Duration::from_millis(180);

pub const PAGE_DURATION: Duration = Duration::from_millis(260);
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageFrame {
    pub progress: f32,
    pub needs_frame: bool,
}
struct PageKey {
    generation: u64,
    started: Instant,
}
#[derive(Default)]
pub struct PageMotion {
    key: Option<PageKey>,
}
impl PageMotion {
    pub fn sample(&mut self, scene: &UiScene, now: Instant) -> PageFrame {
        if self
            .key
            .as_ref()
            .is_none_or(|key| key.generation != scene.generation)
        {
            self.key = Some(PageKey {
                generation: scene.generation,
                started: now,
            });
        }
        let key = self.key.as_ref().expect("page key initialized");
        let phase = (now.saturating_duration_since(key.started).as_secs_f32()
            / PAGE_DURATION.as_secs_f32())
        .clamp(0.0, 1.0);
        PageFrame {
            progress: 1.0 - (1.0 - phase).powi(3),
            needs_frame: phase < 1.0,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PressFrame {
    pub index: Option<usize>,
    pub amount: f32,
    pub needs_frame: bool,
}
struct PressKey {
    generation: u64,
    index: usize,
    title: String,
    style: CardStyle,
    down: bool,
    from: f32,
    started: Instant,
}
impl PressKey {
    fn amount(&self, now: Instant) -> (f32, bool) {
        let duration = if self.down {
            PRESS_DURATION
        } else {
            RELEASE_DURATION
        };
        let elapsed = now.saturating_duration_since(self.started);
        let phase = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
        let inverse = 1.0 - phase;
        let progress = 1.0 - inverse * inverse * inverse;
        let target = if self.down { 1.0 } else { 0.0 };
        (
            self.from + (target - self.from) * progress,
            elapsed < duration && (target - self.from).abs() > f32::EPSILON,
        )
    }
    fn matches(&self, scene: &UiScene) -> bool {
        self.generation == scene.generation
            && scene.items.get(self.index).is_some_and(|card| {
                card.enabled && card.title == self.title && card.style == self.style
            })
    }
}
/// One visual press, held without an idle timer and released for a finite tail.
/// A new page, rail rewindow or lifecycle-hidden overlay discards the old target.
#[derive(Default)]
pub struct PressMotion {
    key: Option<PressKey>,
}
impl PressMotion {
    pub fn sample(&mut self, scene: &UiScene, now: Instant) -> PressFrame {
        let idle = PressFrame {
            index: None,
            amount: 0.0,
            needs_frame: false,
        };
        if scene.overlay && !scene.controls_visible {
            self.key = None;
            return idle;
        }
        if self.key.as_ref().is_some_and(|key| !key.matches(scene)) {
            self.key = None;
        }
        let target = scene
            .pressed_index
            .filter(|index| scene.items.get(*index).is_some_and(|card| card.enabled));
        if let Some(index) = target {
            if self.key.as_ref().is_none_or(|key| key.index != index) {
                let card = &scene.items[index];
                self.key = Some(PressKey {
                    generation: scene.generation,
                    index,
                    title: card.title.clone(),
                    style: card.style,
                    down: true,
                    from: 0.0,
                    started: now,
                });
            }
        }
        let Some(key) = &mut self.key else {
            return idle;
        };
        let down = target == Some(key.index);
        if down != key.down {
            key.from = key.amount(now).0;
            key.down = down;
            key.started = now;
        }
        let (amount, needs_frame) = key.amount(now);
        let frame = PressFrame {
            index: Some(key.index),
            amount,
            needs_frame,
        };
        if !down && !needs_frame {
            self.key = None;
            return idle;
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_scene::{UiCard, UiScene};
    use std::sync::Arc;
    fn scene() -> UiScene {
        let mut scene = UiScene::notice(1, "原版深色主题", "");
        scene.items = Arc::from([UiCard::glass("历史", ""), UiCard::glass("历史", "")]);
        scene
    }
    #[test]
    fn page_transition_is_finite_and_restarts_on_generation() {
        let mut scene = scene();
        let mut motion = PageMotion::default();
        let start = Instant::now();
        assert_eq!(motion.sample(&scene, start).progress, 0.0);
        assert!(motion.sample(&scene, start + PAGE_DURATION / 2).needs_frame);
        assert!(!motion.sample(&scene, start + PAGE_DURATION).needs_frame);
        scene.generation += 1;
        assert_eq!(motion.sample(&scene, start + PAGE_DURATION).progress, 0.0);
    }
    #[test]
    fn press_and_release_are_finite_and_a_held_button_requests_no_idle_frames() {
        let mut scene = scene();
        let mut motion = PressMotion::default();
        let start = Instant::now();
        scene.pressed_index = Some(0);
        assert_eq!(
            motion.sample(&scene, start),
            PressFrame {
                index: Some(0),
                amount: 0.0,
                needs_frame: true
            }
        );
        let middle = motion.sample(&scene, start + PRESS_DURATION / 2);
        assert!((middle.amount - 0.875).abs() < 0.0001);
        for seconds in 1..=60 {
            assert_eq!(
                motion.sample(&scene, start + Duration::from_secs(seconds)),
                PressFrame {
                    index: Some(0),
                    amount: 1.0,
                    needs_frame: false
                }
            );
        }
        let release = start + Duration::from_secs(61);
        scene.pressed_index = None;
        assert_eq!(motion.sample(&scene, release).amount, 1.0);
        let middle = motion.sample(&scene, release + RELEASE_DURATION / 2);
        assert!((middle.amount - 0.125).abs() < 0.0001);
        assert!(middle.needs_frame);
        assert_eq!(
            motion.sample(&scene, release + RELEASE_DURATION),
            PressFrame {
                index: None,
                amount: 0.0,
                needs_frame: false
            }
        );
    }
    #[test]
    fn release_after_unsampled_quick_tap_never_keeps_zero_motion_running() {
        let mut scene = scene();
        let mut motion = PressMotion::default();
        let start = Instant::now();
        scene.pressed_index = Some(0);
        motion.sample(&scene, start);
        scene.pressed_index = None;
        let released = motion.sample(&scene, start);
        assert_eq!(
            released,
            PressFrame {
                index: None,
                amount: 0.0,
                needs_frame: false
            }
        );
    }
    #[test]
    fn interrupted_press_reverses_from_current_amount_and_never_retargets_stale_cards() {
        let mut scene = scene();
        let mut motion = PressMotion::default();
        let start = Instant::now();
        scene.pressed_index = Some(0);
        motion.sample(&scene, start);
        let half = start + PRESS_DURATION / 2;
        let before = motion.sample(&scene, half).amount;
        scene.pressed_index = None;
        assert_eq!(motion.sample(&scene, half).amount, before);
        scene.pressed_index = Some(0);
        let now = half + RELEASE_DURATION / 2;
        let reverse = motion.sample(&scene, now).amount;
        assert!(reverse < before);
        scene.message = "进度刷新".into();
        Arc::make_mut(&mut scene.items)[0].subtitle = "缓存更新".into();
        assert_eq!(motion.sample(&scene, now).amount, reverse);
        scene.generation += 1;
        assert_eq!(motion.sample(&scene, now).amount, 0.0);
        scene.overlay = true;
        scene.controls_visible = false;
        assert!(!motion.sample(&scene, now).needs_frame);
        scene.controls_visible = true;
        Arc::make_mut(&mut scene.items)[0].enabled = false;
        assert_eq!(motion.sample(&scene, now).index, None);
    }
    #[test]
    fn focus_ignores_disabled_cards() {
        let mut scene = scene();
        Arc::make_mut(&mut scene.items)[0].enabled = false;
        assert!(
            !FocusMotion::default()
                .sample(&scene, Instant::now())
                .needs_frame
        );
    }
    #[test]
    fn original_cubic_transition_settles_and_requests_no_idle_frames() {
        let scene = scene();
        let mut motion = FocusMotion::default();
        let start = Instant::now();
        assert_eq!(
            motion.sample(&scene, start),
            FocusFrame {
                progress: 0.0,
                needs_frame: true
            }
        );
        let middle = motion.sample(&scene, start + Duration::from_millis(210));
        assert!((middle.progress - 0.875).abs() < 0.0001);
        assert!(middle.needs_frame);
        assert_eq!(
            motion.sample(&scene, start + FOCUS_DURATION),
            FocusFrame {
                progress: 1.0,
                needs_frame: false
            }
        );
        for seconds in 1..=60 {
            assert_eq!(
                motion.sample(&scene, start + Duration::from_secs(seconds)),
                FocusFrame {
                    progress: 1.0,
                    needs_frame: false
                }
            );
        }
    }
    #[test]
    fn same_card_data_updates_do_not_restart_but_identity_changes_do() {
        let mut scene = scene();
        let mut motion = FocusMotion::default();
        let start = Instant::now();
        motion.sample(&scene, start);
        scene.message = "图片/进度完成".into();
        Arc::make_mut(&mut scene.items)[0].subtitle = "新进度".into();
        assert!(
            !motion
                .sample(&scene, start + Duration::from_secs(1))
                .needs_frame
        );
        scene.focus_index = 1; // even a duplicate label is a different focus target
        assert_eq!(
            motion
                .sample(&scene, start + Duration::from_secs(2))
                .progress,
            0.0
        );
        scene.generation = 2;
        assert_eq!(
            motion
                .sample(&scene, start + Duration::from_secs(3))
                .progress,
            0.0
        );
    }
    #[test]
    fn hidden_controls_and_empty_scenes_never_keep_the_gpu_animated() {
        let mut scene = scene();
        let mut motion = FocusMotion::default();
        let start = Instant::now();
        motion.sample(&scene, start);
        scene.overlay = true;
        scene.controls_visible = false;
        assert_eq!(
            motion.sample(&scene, start),
            FocusFrame {
                progress: 1.0,
                needs_frame: false
            }
        );
        scene.controls_visible = true;
        assert!(motion.sample(&scene, start).needs_frame);
        scene.items = Arc::from([]);
        assert!(!motion.sample(&scene, start).needs_frame);
    }
}
