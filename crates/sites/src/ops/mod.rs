//! Operations on the sites of an inventory (plan §6, §8).
//!
//! - [`model`]: the planner's vocabulary: requests, what a site reports,
//!   plans, steps, outcomes' reasons.
//! - [`plan`]: the pure planner (plan §6.3, §6.7 policies, §6.9) and the
//!   [`BatchPlan`](plan::BatchPlan) typestate: only a bound plan can be
//!   applied.
//! - [`runner`]: the same work on many sites, a bounded number at once.
//! - [`list`]: which plugins each site has, with variants (`wp list`).
//!
//! The planner is pure: no I/O, no async, no transport; [`list`] and
//! [`runner`] do the I/O.

pub mod list;
pub mod model;
mod order;
pub mod plan;
pub mod runner;
mod variants;
mod version;
