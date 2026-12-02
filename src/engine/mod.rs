//! Headless data engine.
//!
//! Everything in this module is independent of GPUI and can run in tests or a
//! background worker.

pub mod cache;

pub use cache::{PAGE_CACHE_CAPACITY, PAGE_SIZE, PageCache};
