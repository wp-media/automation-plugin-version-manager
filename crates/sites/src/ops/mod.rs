//! Operations on the sites of an inventory (plan §8).
//!
//! - [`runner`]: the same work on many sites, bounded and in order.
//! - [`staging`]: the run's private staging directory on a site, and the
//!   verified upload of plugin zips into it (plan §6.6).

pub mod runner;
pub mod staging;
