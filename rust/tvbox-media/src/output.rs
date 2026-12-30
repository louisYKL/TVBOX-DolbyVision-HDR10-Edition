//! Generation- and capability-gated HDR output state machine.
//! Android/NDK bindings consume the returned action; this module never treats a
//! preflight hint as output evidence and always has an explicit BT.709 reset.
use crate::hdr::{Confidence, HdrDecision, Mode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputAction {
    ResetBt709 { generation: u64 },
    Apply { generation: u64, mode: Mode },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputError {
    StaleGeneration,
    Unsupported,
    NotConfirmed,
}

pub struct HdrOutputManager {
    generation: u64,
    applied: Option<(u64, Mode)>,
}

impl Default for HdrOutputManager {
    fn default() -> Self {
        Self::new()
    }
}

impl HdrOutputManager {
    pub const fn new() -> Self {
        Self {
            generation: 0,
            applied: None,
        }
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub const fn applied(&self) -> Option<(u64, Mode)> {
        self.applied
    }

    /// Invalidates the old surface/source and emits an explicit SDR reset.
    pub fn reset(&mut self, generation: u64) -> OutputAction {
        if generation > self.generation {
            self.generation = generation;
        }
        self.applied = None;
        OutputAction::ResetBt709 {
            generation: self.generation,
        }
    }

    /// Accepts only a confirmed HDR decision for the current generation and a
    /// matching display capability bit. Unknown/SDR/unsupported states reset.
    pub fn accept(
        &mut self,
        decision: HdrDecision,
        display_types: u32,
    ) -> Result<OutputAction, OutputError> {
        if decision.playback_generation < self.generation {
            return Err(OutputError::StaleGeneration);
        }
        if decision.playback_generation > self.generation {
            self.generation = decision.playback_generation;
            self.applied = None;
        }
        if decision.confidence != Confidence::Confirmed {
            self.applied = None;
            return Ok(OutputAction::ResetBt709 {
                generation: self.generation,
            });
        }
        let capability = decision.required_capability();
        if capability == 0 || display_types & capability == 0 {
            self.applied = None;
            return Ok(OutputAction::ResetBt709 {
                generation: self.generation,
            });
        }
        if matches!(decision.mode, Mode::Unknown | Mode::Sdr) {
            self.applied = None;
            return Ok(OutputAction::ResetBt709 {
                generation: self.generation,
            });
        }
        self.applied = Some((self.generation, decision.mode));
        Ok(OutputAction::Apply {
            generation: self.generation,
            mode: decision.mode,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdr::Reason;

    fn decision(generation: u64, mode: Mode, confidence: Confidence) -> HdrDecision {
        HdrDecision {
            playback_generation: generation,
            track: 1,
            mode,
            confidence,
            reason: Reason::Transfer,
            sources: 2,
        }
    }

    #[test]
    fn unknown_sdr_and_unsupported_always_reset() {
        let mut manager = HdrOutputManager::new();
        assert_eq!(
            manager.accept(decision(1, Mode::Hdr10, Confidence::Confirmed), 1 << 1),
            Ok(OutputAction::ResetBt709 { generation: 1 })
        );
        assert_eq!(
            manager.accept(
                decision(1, Mode::Unknown, Confidence::Insufficient),
                u32::MAX
            ),
            Ok(OutputAction::ResetBt709 { generation: 1 })
        );
        assert_eq!(manager.applied(), None);
        assert_eq!(
            manager.accept(decision(1, Mode::Sdr, Confidence::Confirmed), u32::MAX),
            Ok(OutputAction::ResetBt709 { generation: 1 })
        );
    }

    #[test]
    fn confirmed_matching_type_applies_and_old_callback_is_rejected() {
        let mut manager = HdrOutputManager::new();
        assert_eq!(
            manager.accept(decision(8, Mode::Hdr10, Confidence::Confirmed), 1 << 2),
            Ok(OutputAction::Apply {
                generation: 8,
                mode: Mode::Hdr10,
            })
        );
        assert_eq!(manager.applied(), Some((8, Mode::Hdr10)));
        assert_eq!(
            manager.accept(decision(7, Mode::Hlg, Confidence::Confirmed), 1 << 3),
            Err(OutputError::StaleGeneration)
        );
        assert_eq!(manager.applied(), Some((8, Mode::Hdr10)));
    }

    #[test]
    fn surface_reset_clears_previous_output_before_new_generation() {
        let mut manager = HdrOutputManager::new();
        manager
            .accept(
                decision(3, Mode::DolbyVision, Confidence::Confirmed),
                1 << 1,
            )
            .unwrap();
        assert_eq!(manager.reset(4), OutputAction::ResetBt709 { generation: 4 });
        assert_eq!(manager.applied(), None);
        assert_eq!(manager.generation(), 4);
    }
}
