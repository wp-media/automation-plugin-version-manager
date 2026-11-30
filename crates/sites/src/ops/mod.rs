//! Lifecycle operations on sites (plan §6).
//!
//! - [`model`]: the planner's vocabulary: requests, what a site reports,
//!   plans, steps, outcomes' reasons.
//! - [`plan`]: the pure planner (plan §6.3, §6.7 policies, §6.9) and the
//!   [`BatchPlan`](plan::BatchPlan) typestate: only a bound plan can be
//!   applied.
//!
//! Everything here is pure: no I/O, no async, no transport.

pub mod model;
mod order;
pub mod plan;
mod variants;
mod version;
