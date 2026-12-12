//! UpdateDeck core: everything that does not depend on a GUI or on a specific
//! operating system.
//!
//! * [`model`]: what a scan produces (observations, reports, rows).
//! * [`version`]: source-specific version comparison.
//! * [`engine`]: runs source adapters off the calling thread with bounded
//!   concurrency, per-source timeouts and cancellation, streaming events.
//! * [`reconcile`]: turns source reports into dashboard rows: confirmed
//!   matching, deduplication, status and next action.
//! * [`process`]: subprocess runner that honors cancellation and deadlines.
//! * [`cache`]: last-known inventory on disk, so the UI renders instantly.
//! * [`redact`]: keeps credentials in URLs out of what is shown and saved.
//! * [`files`]: owner-only, atomic, size-limited files in the data folder.
//! * [`matrix`]: the coverage matrix (detect / check / guide / apply).
//! * [`fixture`]: deterministic synthetic data for UI and performance tests.
//!
//! The crate is reusable from a future CLI or read-only MCP server; it never
//! installs anything.

pub mod cache;
pub mod engine;
pub mod files;
pub mod fixture;
pub mod matrix;
pub mod model;
pub mod process;
pub mod reconcile;
pub mod redact;
pub mod session;
pub mod settings;
pub mod timefmt;
pub mod version;

pub use model::*;
