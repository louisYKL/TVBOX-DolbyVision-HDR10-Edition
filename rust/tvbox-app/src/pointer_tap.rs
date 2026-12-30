//! One delayed fullscreen single tap: double taps must not first toggle the
//! transport panel. Visible controls still activate immediately. Navigation,
//! other input or a double tap cancels this in-memory, data-only confirmation.

use std::time::{Duration, Instant};
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TapPoint {
    pub start: (f32, f32),
    pub end: (f32, f32),
}
struct Pending {
    point: TapPoint,
    generation: u64,
    deadline: Instant,
}
#[derive(Default)]
pub struct TapConfirmation {
    pending: Option<Pending>,
}
impl TapConfirmation {
    pub fn queue(&mut self, point: TapPoint, generation: u64, now: Instant, timeout: Duration) {
        self.pending = Some(Pending {
            point,
            generation,
            deadline: now + timeout.min(Duration::from_secs(1)),
        });
    }
    pub fn cancel(&mut self) {
        self.pending = None;
    }
    pub fn take_ready(&mut self, generation: u64, now: Instant) -> Option<TapPoint> {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.generation != generation)
        {
            self.pending = None;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline)
        {
            self.pending.take().map(|pending| pending.point)
        } else {
            None
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn point() -> TapPoint {
        TapPoint {
            start: (10.0, 20.0),
            end: (10.0, 20.0),
        }
    }
    #[test]
    fn single_tap_confirms_once_after_the_double_tap_interval() {
        let mut taps = TapConfirmation::default();
        let now = Instant::now();
        taps.queue(point(), 1, now, Duration::from_millis(300));
        assert_eq!(taps.take_ready(1, now + Duration::from_millis(299)), None);
        assert_eq!(
            taps.take_ready(1, now + Duration::from_millis(300)),
            Some(point())
        );
        assert_eq!(taps.take_ready(1, now + Duration::from_secs(1)), None);
    }
    #[test]
    fn double_tap_other_input_and_navigation_discard_pending_actions() {
        let now = Instant::now();
        let mut taps = TapConfirmation::default();
        taps.queue(point(), 1, now, Duration::from_millis(300));
        taps.cancel();
        assert_eq!(taps.take_ready(1, now + Duration::from_secs(1)), None);
        taps.queue(point(), 1, now, Duration::from_millis(300));
        assert_eq!(taps.take_ready(2, now + Duration::from_secs(1)), None);
        assert_eq!(taps.take_ready(1, now + Duration::from_secs(1)), None);
    }
}
