//! Data Wrangler: a local-first data wrangling application.
//!
//! [`engine`] and [`state::history`] are independent of GPUI and can be tested
//! without a window. [`state::WorkspaceState`] coordinates the engine with
//! asynchronous work, and [`ui`] renders the native workspace around it.

pub mod engine;
pub mod state;
pub mod ui;
