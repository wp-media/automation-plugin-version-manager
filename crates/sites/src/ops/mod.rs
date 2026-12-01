//! Operations on the sites of an inventory (plan §6, §8).
//!
//! - [`model`]: the planner's vocabulary: requests, what a site reports,
//!   plans, steps, outcomes' reasons.
//! - [`plan`]: the pure planner (plan §6.3, §6.7 policies, §6.9) and the
//!   [`BatchPlan`](plan::BatchPlan) typestate: only a bound plan can be
//!   applied.
//! - [`runner`]: the same work on many sites, a bounded number at once.
//! - [`list`]: which plugins each site has, with variants (`wp list`).
//! - [`status`]: whether plugins are installed or active, as assertions
//!   (`wp status`, `wp is-installed`, `wp is-active`).
//! - [`report`]: what an applied plan did (honest outcomes, plan §4.5);
//!   [`record`]: what its renderers read of the applied plan.
//! - [`verify`]: the executor's predicates (plan §6.4); `apply` (crate
//!   private): the executor, behind [`SiteManager::apply`](crate::SiteManager::apply).
//! - [`staging`]: the run's private staging directory on a site, and the
//!   verified upload of plugin zips into it (plan §6.6).
//! - [`run`]: `wp run`, one WP-CLI command passed through to each site
//!   under its lock (plan §6.12).
//! - [`ownership`]: the ownership check and repair ladder of a plugin's
//!   files (plan §6.8), run by the executor's `Own` steps.
//! - `install` (crate private): an install's packages staged before the
//!   site's first step and removed after its last (plan §6.7).
//! - [`words`]: how plans and results read, with stable kinds (shared by
//!   the front ends).
//!
//! The planner and the predicates are pure: no I/O, no async, no
//! transport; [`list`], [`status`], [`runner`], [`staging`] and the executor do the
//! I/O.

pub(crate) mod apply;
pub(crate) mod events;
pub(crate) mod install;
pub mod list;
pub mod lock;
pub mod model;
mod order;
pub mod ownership;
pub mod plan;
pub mod record;
pub mod report;
pub mod run;
pub mod runner;
pub mod staging;
pub mod status;
mod variants;
pub mod verify;
mod version;
pub mod words;
