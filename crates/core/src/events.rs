//! The canonical timed parameter event and its admission rules (TDD section 6).
//!
//! An event set is admitted or rejected as a whole *before* any of it is
//! applied: a rejected set changes nothing and audio continues with the
//! previous patch.

use crate::params::ParamId;

/// Most events accepted in one process or flush call.
pub const MAX_EVENTS: usize = 4096;

/// "Set parameter `id` to plain value `value` before the sample at `offset`".
///
/// `offset` counts frames from the start of the block. `offset == frames` is
/// the end boundary of the block: the change takes effect with the first
/// sample of the next block, exactly as if it had been sent there at offset
/// zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimedEvent {
    pub offset: u32,
    /// Stable parameter ID. An ID this build does not know is well-formed
    /// and ignored (counted), not an error.
    pub id: u32,
    /// Plain value. Finite out-of-range values are clamped.
    pub value: f64,
}

impl TimedEvent {
    /// An event for a known parameter.
    #[inline]
    pub fn new(offset: u32, id: ParamId, value: f64) -> TimedEvent {
        TimedEvent { offset, id: id.id(), value }
    }
}

/// Why an event set was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventError {
    /// More than [`MAX_EVENTS`] entries.
    TooMany,
    /// An offset beyond the end boundary of the block.
    OffsetOutOfRange,
    /// Offsets go backwards.
    Unordered,
    /// A NaN or infinite value.
    NonFinite,
}

/// Checks a whole event set against a block of `frames` frames. Bounded by
/// the cap: at most `MAX_EVENTS + 1` entries are looked at.
pub fn validate(events: &[TimedEvent], frames: usize) -> Result<(), EventError> {
    if events.len() > MAX_EVENTS {
        return Err(EventError::TooMany);
    }
    let mut last = 0u32;
    for e in events {
        if e.offset as usize > frames {
            return Err(EventError::OffsetOutOfRange);
        }
        if e.offset < last {
            return Err(EventError::Unordered);
        }
        if !e.value.is_finite() {
            return Err(EventError::NonFinite);
        }
        last = e.offset;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_rules() {
        let e = |offset, value| TimedEvent::new(offset, ParamId::Mix, value);
        assert_eq!(validate(&[], 0), Ok(()));
        assert_eq!(validate(&[e(0, 0.5), e(0, 0.6), e(7, 0.1), e(64, 0.2)], 64), Ok(()), "offset == frames is the end boundary");
        assert_eq!(validate(&[e(65, 0.5)], 64), Err(EventError::OffsetOutOfRange));
        assert_eq!(validate(&[e(1, 0.5)], 0), Err(EventError::OffsetOutOfRange));
        assert_eq!(validate(&[e(8, 0.5), e(7, 0.5)], 64), Err(EventError::Unordered));
        assert_eq!(validate(&[e(8, f64::NAN)], 64), Err(EventError::NonFinite));
        assert_eq!(validate(&[e(8, f64::NEG_INFINITY)], 64), Err(EventError::NonFinite));
        // Unknown IDs are well-formed.
        assert_eq!(validate(&[TimedEvent { offset: 3, id: 9999, value: 1.0 }], 64), Ok(()));
        let many = vec![e(0, 0.5); MAX_EVENTS];
        assert_eq!(validate(&many, 64), Ok(()));
        let too_many = vec![e(0, 0.5); MAX_EVENTS + 1];
        assert_eq!(validate(&too_many, 64), Err(EventError::TooMany));
    }
}
