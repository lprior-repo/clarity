#![warn(clippy::unwrap_used)]
#![warn(clippy::expect_used)]
#![warn(clippy::panic)]
#![warn(clippy::pedantic)]
#![warn(clippy::nursery)]
#![forbid(unsafe_code)]

//! Shell-side wall-clock observation for the domain `Timestamp` newtype (§28).
//!
//! The domain core is side-effect free; the only place that reads the system
//! clock for a Clarity `Timestamp` is here, so `Timestamp::epoch` stays pure and
//! callers that need the real current time go through `now_timestamp`.

use crate::domain::newtypes::Timestamp;

/// Observe the current UTC time once and build a validated `Timestamp`.
///
/// Falls back to `Timestamp::epoch` if the observed value fails validation, so
/// the shell never panics on a malformed clock reading.
#[must_use]
pub fn now_timestamp() -> Timestamp {
  Timestamp::new(chrono::Utc::now().to_rfc3339()).unwrap_or_else(|_| Timestamp::epoch())
}
