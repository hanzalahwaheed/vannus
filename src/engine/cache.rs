//! Fixed-size LRU cache for table pages.
//!
//! The cache also tracks pages that are currently being loaded, so the UI can
//! avoid starting the same read twice.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use polars::prelude::DataFrame;

/// Number of rows in one table page.
pub const PAGE_SIZE: usize = 500;

/// Default number of pages kept in memory.
pub const PAGE_CACHE_CAPACITY: usize = 12;

#[derive(Debug, Clone)]
struct CacheEntry {
    frame: Arc<DataFrame>,
    last_used: u64,
}

/// A least-recently-used page cache with in-flight load tracking.
///
/// Cloning shares the cached frames through their [`Arc`], so a clone used by
/// a background export never copies row data.
#[derive(Debug, Clone)]
pub struct PageCache {
    capacity: usize,
    entries: HashMap<usize, CacheEntry>,
    in_flight: HashSet<usize>,
    clock: u64,
}

impl Default for PageCache {
    fn default() -> Self {
        Self::with_default_capacity()
    }
}

impl PageCache {
    /// Create a cache that keeps at most `capacity` pages.
    ///
    /// # Panics
    ///
    /// Panics when `capacity` is zero.
    pub fn new(capacity: usize) -> Self {
        assert!(
            capacity > 0,
            "page cache capacity must be greater than zero"
        );
        Self {
            capacity,
            entries: HashMap::with_capacity(capacity),
            in_flight: HashSet::new(),
            clock: 0,
        }
    }

    /// Create the default 12-entry cache.
    pub fn with_default_capacity() -> Self {
        Self::new(PAGE_CACHE_CAPACITY)
    }

    /// Maximum number of cached pages.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of cached pages.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return `true` when no page is cached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of pages currently being loaded.
    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    /// Read a cached page and mark it as recently used.
    pub fn get(&mut self, page: usize) -> Option<Arc<DataFrame>> {
        self.clock += 1;
        let clock = self.clock;
        let entry = self.entries.get_mut(&page)?;
        entry.last_used = clock;
        Some(Arc::clone(&entry.frame))
    }

    /// Read a cached page without changing its recency.
    pub fn peek(&self, page: usize) -> Option<&Arc<DataFrame>> {
        self.entries.get(&page).map(|entry| &entry.frame)
    }

    /// Return `true` when a page is cached.
    pub fn contains(&self, page: usize) -> bool {
        self.entries.contains_key(&page)
    }

    /// Return `true` when a page is being loaded.
    pub fn is_in_flight(&self, page: usize) -> bool {
        self.in_flight.contains(&page)
    }

    /// Try to start loading a page.
    ///
    /// Returns `false` when the page is already cached or already in flight.
    pub fn begin_load(&mut self, page: usize) -> bool {
        if self.entries.contains_key(&page) || self.in_flight.contains(&page) {
            return false;
        }
        self.in_flight.insert(page);
        true
    }

    /// Finish a page load and insert the frame.
    ///
    /// The least recently used page is evicted when the cache is full. Returns
    /// the evicted page index, if any.
    pub fn finish_load(&mut self, page: usize, frame: Arc<DataFrame>) -> Option<usize> {
        self.in_flight.remove(&page);
        self.insert(page, frame)
    }

    /// Abandon a page load.
    pub fn cancel_load(&mut self, page: usize) -> bool {
        self.in_flight.remove(&page)
    }

    /// Insert a page, evicting the least recently used page when necessary.
    ///
    /// Returns the evicted page index, if any.
    pub fn insert(&mut self, page: usize, frame: Arc<DataFrame>) -> Option<usize> {
        if let Some(entry) = self.entries.get_mut(&page) {
            entry.frame = frame;
            self.clock += 1;
            entry.last_used = self.clock;
            return None;
        }

        let evicted = if self.entries.len() >= self.capacity {
            self.entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(index, _)| *index)
        } else {
            None
        };

        if let Some(index) = evicted {
            self.entries.remove(&index);
        }

        self.clock += 1;
        self.entries.insert(
            page,
            CacheEntry {
                frame,
                last_used: self.clock,
            },
        );
        evicted
    }

    /// Remove one cached page.
    pub fn remove(&mut self, page: usize) -> Option<Arc<DataFrame>> {
        self.entries.remove(&page).map(|entry| entry.frame)
    }

    /// Remove every cached page. In-flight loads are kept.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Remove every cached page and forget every in-flight load.
    pub fn clear_all(&mut self) {
        self.entries.clear();
        self.in_flight.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(value: i32) -> Arc<DataFrame> {
        use polars::prelude::*;
        Arc::new(df!("value" => &[value]).unwrap())
    }

    #[test]
    fn caches_and_returns_shared_frames() {
        let mut cache = PageCache::with_default_capacity();
        let page = frame(1);
        assert_eq!(cache.insert(3, Arc::clone(&page)), None);
        assert!(cache.contains(3));
        assert_eq!(cache.len(), 1);

        let cached = cache.get(3).unwrap();
        assert!(Arc::ptr_eq(&cached, &page));
        assert_eq!(cache.peek(3).unwrap().height(), 1);
    }

    #[test]
    fn evicts_least_recently_used_page() {
        let mut cache = PageCache::new(3);
        cache.insert(0, frame(0));
        cache.insert(1, frame(1));
        cache.insert(2, frame(2));

        // Touch 0 so that 1 becomes the least recently used page.
        assert!(cache.get(0).is_some());
        assert_eq!(cache.insert(3, frame(3)), Some(1));
        assert!(cache.contains(0));
        assert!(!cache.contains(1));
        assert!(cache.contains(2));
        assert!(cache.contains(3));
        assert_eq!(cache.len(), 3);
    }

    #[test]
    fn replacing_a_page_does_not_evict() {
        let mut cache = PageCache::new(2);
        cache.insert(0, frame(0));
        cache.insert(1, frame(1));
        assert_eq!(cache.insert(0, frame(9)), None);
        assert_eq!(cache.len(), 2);
        assert_eq!(
            cache
                .get(0)
                .unwrap()
                .column("value")
                .unwrap()
                .i32()
                .unwrap()
                .get(0),
            Some(9)
        );
    }

    #[test]
    fn tracks_in_flight_pages() {
        let mut cache = PageCache::new(2);
        assert!(cache.begin_load(7));
        assert!(cache.is_in_flight(7));
        assert!(!cache.contains(7));
        assert!(!cache.begin_load(7));
        assert_eq!(cache.in_flight_count(), 1);

        let evicted = cache.finish_load(7, frame(7));
        assert_eq!(evicted, None);
        assert!(!cache.is_in_flight(7));
        assert!(cache.contains(7));
        assert_eq!(cache.in_flight_count(), 0);
    }

    #[test]
    fn cached_page_cannot_be_loaded_again() {
        let mut cache = PageCache::new(2);
        cache.insert(0, frame(0));
        assert!(!cache.begin_load(0));
        assert_eq!(cache.in_flight_count(), 0);
    }

    #[test]
    fn cancel_removes_in_flight_marker() {
        let mut cache = PageCache::new(2);
        assert!(cache.begin_load(4));
        assert!(cache.cancel_load(4));
        assert!(!cache.is_in_flight(4));
        assert!(!cache.cancel_load(4));
        assert!(cache.begin_load(4));
    }

    #[test]
    fn finishing_unknown_load_still_inserts() {
        let mut cache = PageCache::new(2);
        assert_eq!(cache.finish_load(1, frame(1)), None);
        assert!(cache.contains(1));
    }

    #[test]
    fn clear_keeps_in_flight_but_clear_all_drops_them() {
        let mut cache = PageCache::new(2);
        cache.insert(0, frame(0));
        assert!(cache.begin_load(1));

        cache.clear();
        assert!(cache.is_empty());
        assert!(cache.is_in_flight(1));

        cache.clear_all();
        assert!(!cache.is_in_flight(1));
    }

    #[test]
    fn remove_returns_and_drops_page() {
        let mut cache = PageCache::new(2);
        cache.insert(0, frame(0));
        assert!(cache.remove(0).is_some());
        assert!(cache.remove(0).is_none());
        assert!(cache.is_empty());
    }

    #[test]
    fn default_capacity_is_twelve_pages_of_five_hundred_rows() {
        let cache = PageCache::default();
        assert_eq!(cache.capacity(), 12);
        assert_eq!(PAGE_SIZE, 500);
        assert_eq!(PAGE_CACHE_CAPACITY, 12);
    }
}
