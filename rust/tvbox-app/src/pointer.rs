//! Bounded pointer ownership shared by touch, stylus and mouse input. Android
//! events remain on the activity thread; no view/window pointer is retained.
//! A release after a drag, cancellation, second pointer or navigation is never
//! converted into a click. Hover and wheel movement do not activate a card.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerKind {
    Touch,
    Stylus,
    Mouse,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerPhase {
    Down,
    Move,
    Up,
    Cancel,
    AdditionalPointer,
    Hover,
    Scroll,
    ButtonPress,
    ButtonRelease,
}
#[derive(Clone, Copy, Debug)]
pub struct PointerEvent {
    pub phase: PointerPhase,
    pub kind: PointerKind,
    pub id: i32,
    pub x: f32,
    pub y: f32,
    pub time_ns: i64,
    pub buttons: i32,
    pub wheel_x: f32,
    pub wheel_y: f32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerGesture {
    Hover {
        x: f32,
        y: f32,
    },
    Tap {
        start: (f32, f32),
        end: (f32, f32),
    },
    DoubleTap {
        start: (f32, f32),
        end: (f32, f32),
    },
    LongPress {
        x: f32,
        y: f32,
    },
    Drag {
        start: (f32, f32),
        end: (f32, f32),
        delta: (f32, f32),
        horizontal: bool,
        finished: bool,
    },
    Scroll {
        x: f32,
        y: f32,
        horizontal: i32,
        vertical: i32,
    },
    Back,
}
#[derive(Clone, Copy)]
struct Press {
    kind: PointerKind,
    id: i32,
    start: (f32, f32),
    previous: (f32, f32),
    time_ns: i64,
    axis: Option<bool>,
}
#[derive(Clone, Copy)]
struct Tap {
    kind: PointerKind,
    end: (f32, f32),
    time_ns: i64,
}

pub struct PointerTracker {
    press: Option<Press>,
    tap: Option<Tap>,
    generation: u64,
    buttons: i32,
    wheel: (f32, f32),
    slop: f32,
    double_slop: f32,
    double_ns: i64,
    long_ns: i64,
}
impl Default for PointerTracker {
    fn default() -> Self {
        Self::new(8.0, 100.0, 300, 500)
    }
}
impl PointerTracker {
    /// Android supplies ViewConfiguration values in window pixels/milliseconds.
    pub fn new(slop: f32, double_slop: f32, double_ms: i32, long_ms: i32) -> Self {
        Self {
            press: None,
            tap: None,
            generation: 0,
            buttons: 0,
            wheel: (0.0, 0.0),
            slop: if slop.is_finite() {
                slop.clamp(1.0, 256.0)
            } else {
                8.0
            },
            double_slop: if double_slop.is_finite() {
                double_slop.clamp(1.0, 512.0)
            } else {
                100.0
            },
            double_ns: i64::from(double_ms.clamp(1, 1000)) * 1_000_000,
            long_ns: i64::from(long_ms.clamp(1, 2000)) * 1_000_000,
        }
    }
    pub fn cancel(&mut self) {
        self.press = None;
        self.tap = None;
        // Keep the mouse-button latch until its release. Navigation while a
        // right/back button is still held must not emit a second back action.
        self.wheel = (0.0, 0.0);
    }
    /// A lost input queue/focus must not keep button state from a device whose
    /// release events can no longer reach this activity.
    pub fn reset(&mut self) {
        self.cancel();
        self.buttons = 0;
    }
    pub fn double_tap_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(self.double_ns as u64)
    }
    pub fn is_pressed(&self) -> bool {
        self.press.is_some()
    }
    pub fn event(&mut self, event: PointerEvent, generation: u64) -> Option<PointerGesture> {
        if generation != self.generation {
            self.cancel();
            self.generation = generation;
        }
        if matches!(
            event.phase,
            PointerPhase::Cancel | PointerPhase::AdditionalPointer
        ) || !event.x.is_finite()
            || !event.y.is_finite()
            || event.time_ns < 0
        {
            self.cancel();
            return None;
        }
        let back_pressed = event.buttons & !self.buttons & (2 | 8) != 0;
        self.buttons = event.buttons;
        if event.kind == PointerKind::Mouse && back_pressed {
            self.press = None;
            self.tap = None;
            return Some(PointerGesture::Back);
        }
        match event.phase {
            PointerPhase::Down => {
                if event.kind == PointerKind::Mouse && event.buttons & (2 | 8) != 0 {
                    return None;
                }
                self.press = Some(Press {
                    kind: event.kind,
                    id: event.id,
                    start: (event.x, event.y),
                    previous: (event.x, event.y),
                    time_ns: event.time_ns,
                    axis: None,
                });
                None
            }
            PointerPhase::Move | PointerPhase::Up => {
                let mut press = self.press.take()?;
                if press.kind != event.kind || press.id != event.id || event.time_ns < press.time_ns
                {
                    self.tap = None;
                    return None;
                }
                let dx = event.x - press.start.0;
                let dy = event.y - press.start.1;
                if press.axis.is_none() && dx * dx + dy * dy > self.slop * self.slop {
                    press.axis = Some(dx.abs() >= dy.abs());
                    self.tap = None;
                }
                if let Some(horizontal) = press.axis {
                    let result = PointerGesture::Drag {
                        start: press.start,
                        end: (event.x, event.y),
                        delta: (event.x - press.previous.0, event.y - press.previous.1),
                        horizontal,
                        finished: event.phase == PointerPhase::Up,
                    };
                    press.previous = (event.x, event.y);
                    if event.phase != PointerPhase::Up {
                        self.press = Some(press);
                    }
                    return Some(result);
                }
                if event.phase != PointerPhase::Up {
                    self.press = Some(press);
                    return None;
                }
                if event.time_ns - press.time_ns >= self.long_ns {
                    self.tap = None;
                    return Some(PointerGesture::LongPress {
                        x: event.x,
                        y: event.y,
                    });
                }
                let end = (event.x, event.y);
                let double = self.tap.take().is_some_and(|tap| {
                    let elapsed = event.time_ns - tap.time_ns;
                    let dx = event.x - tap.end.0;
                    let dy = event.y - tap.end.1;
                    tap.kind == event.kind
                        && elapsed >= 0
                        && elapsed <= self.double_ns
                        && dx * dx + dy * dy <= self.double_slop * self.double_slop
                });
                if double {
                    Some(PointerGesture::DoubleTap {
                        start: press.start,
                        end,
                    })
                } else {
                    self.tap = Some(Tap {
                        kind: event.kind,
                        end,
                        time_ns: event.time_ns,
                    });
                    Some(PointerGesture::Tap {
                        start: press.start,
                        end,
                    })
                }
            }
            PointerPhase::Hover => (event.kind == PointerKind::Mouse && self.press.is_none())
                .then_some(PointerGesture::Hover {
                    x: event.x,
                    y: event.y,
                }),
            PointerPhase::Scroll => {
                self.press = None;
                self.tap = None;
                if !event.wheel_x.is_finite() || !event.wheel_y.is_finite() {
                    return None;
                }
                self.wheel.0 = (self.wheel.0 + event.wheel_x.clamp(-8.0, 8.0)).clamp(-8.0, 8.0);
                // Android's positive VSCROLL is upward, whereas UI rows grow down.
                self.wheel.1 = (self.wheel.1 - event.wheel_y.clamp(-8.0, 8.0)).clamp(-8.0, 8.0);
                let horizontal = self.wheel.0.trunc() as i32;
                let vertical = self.wheel.1.trunc() as i32;
                self.wheel.0 -= horizontal as f32;
                self.wheel.1 -= vertical as f32;
                (horizontal != 0 || vertical != 0).then_some(PointerGesture::Scroll {
                    x: event.x,
                    y: event.y,
                    horizontal,
                    vertical,
                })
            }
            PointerPhase::ButtonPress | PointerPhase::ButtonRelease => None,
            PointerPhase::Cancel | PointerPhase::AdditionalPointer => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(phase: PointerPhase, x: f32, y: f32, ms: i64) -> PointerEvent {
        PointerEvent {
            phase,
            kind: PointerKind::Touch,
            id: 0,
            x,
            y,
            time_ns: ms * 1_000_000,
            buttons: 0,
            wheel_x: 0.0,
            wheel_y: 0.0,
        }
    }
    #[test]
    fn touch_stylus_and_mouse_click_use_the_same_press_release_contract() {
        for kind in [PointerKind::Touch, PointerKind::Stylus, PointerKind::Mouse] {
            let mut tracker = PointerTracker::default();
            let mut down = event(PointerPhase::Down, 10.0, 20.0, 1);
            down.kind = kind;
            assert_eq!(tracker.event(down, 1), None);
            assert!(matches!(
                tracker.event(
                    PointerEvent {
                        phase: PointerPhase::Up,
                        time_ns: 100_000_000,
                        ..down
                    },
                    1
                ),
                Some(PointerGesture::Tap {
                    start: (10.0, 20.0),
                    end: (10.0, 20.0)
                })
            ));
            assert_eq!(
                tracker.event(
                    PointerEvent {
                        phase: PointerPhase::Up,
                        ..down
                    },
                    1
                ),
                None
            );
        }
    }
    #[test]
    fn drags_and_long_presses_never_fall_through_to_clicks() {
        let mut tracker = PointerTracker::default();
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 1), 1);
        assert!(matches!(
            tracker.event(event(PointerPhase::Move, 10.0, 80.0, 50), 1),
            Some(PointerGesture::Drag {
                horizontal: false,
                finished: false,
                ..
            })
        ));
        assert!(matches!(
            tracker.event(event(PointerPhase::Up, 10.0, 80.0, 100), 1),
            Some(PointerGesture::Drag { finished: true, .. })
        ));
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 200), 1);
        assert!(matches!(
            tracker.event(event(PointerPhase::Up, 10.0, 20.0, 800), 1),
            Some(PointerGesture::LongPress { .. })
        ));
    }
    #[test]
    fn cancelled_multitouch_and_stale_navigation_cannot_activate() {
        for phase in [PointerPhase::Cancel, PointerPhase::AdditionalPointer] {
            let mut tracker = PointerTracker::default();
            tracker.event(event(PointerPhase::Down, 10.0, 20.0, 1), 1);
            tracker.event(event(phase, 10.0, 20.0, 2), 1);
            assert_eq!(
                tracker.event(event(PointerPhase::Up, 10.0, 20.0, 3), 1),
                None
            );
        }
        let mut tracker = PointerTracker::default();
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 1), 1);
        assert_eq!(
            tracker.event(event(PointerPhase::Up, 10.0, 20.0, 100), 2),
            None
        );
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 200), 2);
        assert_eq!(
            tracker.event(
                PointerEvent {
                    id: 1,
                    ..event(PointerPhase::Up, 10.0, 20.0, 250)
                },
                2
            ),
            None
        );
    }
    #[test]
    fn wheel_during_a_mouse_press_cancels_release_activation() {
        for wheel_y in [0.25, 1.0, f32::NAN] {
            let mut tracker = PointerTracker::default();
            let down = PointerEvent {
                kind: PointerKind::Mouse,
                buttons: 1,
                ..event(PointerPhase::Down, 10.0, 20.0, 1)
            };
            tracker.event(down, 1);
            assert!(tracker.is_pressed());
            tracker.event(
                PointerEvent {
                    phase: PointerPhase::Scroll,
                    time_ns: 2_000_000,
                    wheel_y,
                    ..down
                },
                1,
            );
            assert!(!tracker.is_pressed());
            assert_eq!(
                tracker.event(
                    PointerEvent {
                        phase: PointerPhase::Up,
                        time_ns: 3_000_000,
                        buttons: 0,
                        ..down
                    },
                    1
                ),
                None
            );
        }
    }
    #[test]
    fn right_and_back_mouse_buttons_emit_one_back_and_no_click() {
        for button in [2, 8] {
            let mut tracker = PointerTracker::default();
            let mut mouse = event(PointerPhase::Down, 10.0, 20.0, 1);
            mouse.kind = PointerKind::Mouse;
            mouse.buttons = button;
            assert_eq!(tracker.event(mouse, 1), Some(PointerGesture::Back));
            assert_eq!(
                tracker.event(
                    PointerEvent {
                        phase: PointerPhase::ButtonPress,
                        ..mouse
                    },
                    1
                ),
                None
            );
            assert_eq!(
                tracker.event(
                    PointerEvent {
                        phase: PointerPhase::Up,
                        buttons: 0,
                        ..mouse
                    },
                    1
                ),
                None
            );
        }
    }
    #[test]
    fn precision_wheel_and_hover_never_emit_clicks_and_have_bounded_steps() {
        let mut tracker = PointerTracker::default();
        let wheel = PointerEvent {
            phase: PointerPhase::Scroll,
            kind: PointerKind::Mouse,
            wheel_y: -0.25,
            ..event(PointerPhase::Hover, 10.0, 20.0, 1)
        };
        for _ in 0..3 {
            assert_eq!(tracker.event(wheel, 1), None);
        }
        assert!(matches!(
            tracker.event(wheel, 1),
            Some(PointerGesture::Scroll {
                vertical: 1,
                horizontal: 0,
                ..
            })
        ));
        assert!(matches!(
            tracker.event(
                PointerEvent {
                    wheel_y: -1.0e20,
                    ..wheel
                },
                1
            ),
            Some(PointerGesture::Scroll { vertical: 8, .. })
        ));
        assert!(matches!(
            tracker.event(
                PointerEvent {
                    phase: PointerPhase::Hover,
                    ..wheel
                },
                1
            ),
            Some(PointerGesture::Hover { .. })
        ));
        assert_eq!(
            tracker.event(
                PointerEvent {
                    wheel_y: f32::NAN,
                    ..wheel
                },
                1
            ),
            None
        );
    }
    #[test]
    fn double_taps_are_bounded_by_time_distance_kind_and_generation() {
        let mut tracker = PointerTracker::default();
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 1), 1);
        tracker.event(event(PointerPhase::Up, 10.0, 20.0, 100), 1);
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 200), 1);
        assert!(matches!(
            tracker.event(event(PointerPhase::Up, 10.0, 20.0, 250), 1),
            Some(PointerGesture::DoubleTap { .. })
        ));
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 300), 1);
        assert!(matches!(
            tracker.event(event(PointerPhase::Up, 10.0, 20.0, 350), 1),
            Some(PointerGesture::Tap { .. })
        ));
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 400), 2);
        assert!(matches!(
            tracker.event(event(PointerPhase::Up, 10.0, 20.0, 450), 2),
            Some(PointerGesture::Tap { .. })
        ));
    }
    #[test]
    fn cancelling_after_mouse_back_keeps_the_button_latched_until_release() {
        let mut tracker = PointerTracker::default();
        let mouse = PointerEvent {
            kind: PointerKind::Mouse,
            buttons: 2,
            ..event(PointerPhase::Down, 10.0, 20.0, 1)
        };
        assert_eq!(tracker.event(mouse, 1), Some(PointerGesture::Back));
        tracker.cancel();
        assert_eq!(
            tracker.event(
                PointerEvent {
                    phase: PointerPhase::ButtonPress,
                    ..mouse
                },
                2
            ),
            None
        );
        assert_eq!(
            tracker.event(
                PointerEvent {
                    phase: PointerPhase::ButtonRelease,
                    buttons: 0,
                    ..mouse
                },
                2
            ),
            None
        );
        assert_eq!(tracker.event(mouse, 2), Some(PointerGesture::Back));
    }
    #[test]
    fn a_reversed_clock_does_not_turn_a_later_press_into_a_double_tap() {
        let mut tracker = PointerTracker::default();
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 100), 1);
        tracker.event(event(PointerPhase::Up, 10.0, 20.0, 200), 1);
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 1), 1);
        assert!(matches!(
            tracker.event(event(PointerPhase::Up, 10.0, 20.0, 50), 1),
            Some(PointerGesture::Tap { .. })
        ));
    }
    #[test]
    fn nonfinite_and_reversed_time_events_cancel_the_press() {
        let mut tracker = PointerTracker::default();
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 100), 1);
        assert_eq!(
            tracker.event(event(PointerPhase::Up, 10.0, 20.0, 99), 1),
            None
        );
        tracker.event(event(PointerPhase::Down, 10.0, 20.0, 200), 1);
        assert_eq!(
            tracker.event(event(PointerPhase::Move, f32::INFINITY, 20.0, 210), 1),
            None
        );
        assert_eq!(
            tracker.event(event(PointerPhase::Up, 10.0, 20.0, 220), 1),
            None
        );
    }
}
