// Tuned pipeline configs derive from their predecessors' defaults field by field, and the
// benchmark stages pass many explicit knobs; both read better as written than restructured.
#![allow(
    clippy::field_reassign_with_default,
    clippy::too_many_arguments,
    clippy::needless_range_loop
)]

pub mod api;
/// The text-encoding detector every reader uses.
pub use oa_charset;
pub mod bench;
pub mod cache;
pub mod cli;
pub mod config;
pub mod dataset;
pub mod error;
pub mod ir;
pub mod jobs;
pub mod metrics;
pub mod ohi;
pub mod ontologybench;
pub mod pipeline;
pub mod preprocess;
pub mod provider;
pub mod schema;
pub mod serializer;
