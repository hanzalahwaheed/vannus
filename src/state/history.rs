//! Linear undo/redo history.
//!
//! The stack stores a list of entries and a cursor that points at the number
//! of applied entries. Undo and redo only move the cursor, so both operations
//! are O(1). Pushing after an undo discards the redo branch.

use serde::{Deserialize, Serialize};

/// A bounded, linear history with an explicit cursor.
///
/// `cursor` is the number of currently applied entries. All entries before
/// the cursor are applied, entries at and after the cursor are redoable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryStack<T> {
    entries: Vec<T>,
    cursor: usize,
}

impl<T> Default for HistoryStack<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> HistoryStack<T> {
    /// Create an empty history.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            cursor: 0,
        }
    }

    /// Create an empty history with space for `capacity` entries.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            cursor: 0,
        }
    }

    /// Number of stored entries, including redoable entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return `true` when no entries are stored.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of applied entries.
    pub fn applied_len(&self) -> usize {
        self.cursor
    }

    /// Number of redoable entries.
    pub fn redo_len(&self) -> usize {
        self.entries.len() - self.cursor
    }

    /// Cursor position. Equal to [`Self::applied_len`].
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// All stored entries, applied and redoable.
    pub fn entries(&self) -> &[T] {
        &self.entries
    }

    /// Only the applied entries.
    pub fn applied(&self) -> &[T] {
        &self.entries[..self.cursor]
    }

    /// Only the redoable entries.
    pub fn pending(&self) -> &[T] {
        &self.entries[self.cursor..]
    }

    /// The most recently applied entry.
    pub fn current(&self) -> Option<&T> {
        self.cursor.checked_sub(1).and_then(|i| self.entries.get(i))
    }

    /// Read an entry by absolute index.
    pub fn get(&self, index: usize) -> Option<&T> {
        self.entries.get(index)
    }

    /// Return `true` when an undo is possible.
    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    /// Return `true` when a redo is possible.
    pub fn can_redo(&self) -> bool {
        self.cursor < self.entries.len()
    }

    /// Push a new entry and apply it.
    ///
    /// Any redo branch is discarded. Returns the index of the new entry.
    pub fn push(&mut self, entry: T) -> usize {
        self.entries.truncate(self.cursor);
        self.entries.push(entry);
        self.cursor = self.entries.len();
        self.cursor - 1
    }

    /// Undo the most recent applied entry.
    ///
    /// Returns the entry that was undone, or `None` when the cursor is at the
    /// start of the history.
    pub fn undo(&mut self) -> Option<&T> {
        if self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        self.entries.get(self.cursor)
    }

    /// Redo the next redoable entry.
    ///
    /// Returns the entry that was applied, or `None` when no redo branch
    /// exists.
    pub fn redo(&mut self) -> Option<&T> {
        if self.cursor >= self.entries.len() {
            return None;
        }
        let entry = self.entries.get(self.cursor);
        self.cursor += 1;
        entry
    }

    /// Enable or disable an applied entry.
    ///
    /// Returns `false` when `index` is out of range or points at a redoable
    /// entry.
    pub fn set_enabled(&mut self, index: usize, enabled: bool) -> bool
    where
        T: HasEnabled,
    {
        if index >= self.cursor {
            return false;
        }
        self.entries[index].set_enabled(enabled);
        true
    }

    /// Toggle an applied entry.
    ///
    /// Returns `false` when `index` points at a redoable entry.
    pub fn toggle(&mut self, index: usize) -> bool
    where
        T: HasEnabled,
    {
        if index >= self.cursor {
            return false;
        }
        let enabled = self.entries[index].is_enabled();
        self.entries[index].set_enabled(!enabled);
        true
    }

    /// Move an applied entry to another applied position.
    ///
    /// Both indexes must point at applied entries. The cursor does not move,
    /// so the redo branch is preserved. Returns `false` when either index is
    /// not applied or the indexes are equal.
    pub fn move_applied(&mut self, from: usize, to: usize) -> bool {
        if from >= self.cursor || to >= self.cursor || from == to {
            return false;
        }
        let entry = self.entries.remove(from);
        self.entries.insert(to, entry);
        true
    }

    /// Remove an applied entry. Redoable entries are preserved.
    ///
    /// Returns the removed entry, or `None` when `index` is not applied.
    pub fn remove_applied(&mut self, index: usize) -> Option<T> {
        if index >= self.cursor {
            return None;
        }
        let removed = self.entries.remove(index);
        self.cursor -= 1;
        Some(removed)
    }

    /// Drop every redoable entry.
    pub fn clear_redo(&mut self) {
        self.entries.truncate(self.cursor);
    }

    /// Remove every entry and reset the cursor.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.cursor = 0;
    }

    /// Replace the full history with applied entries and move the cursor to
    /// the end.
    pub fn replace_all<I>(&mut self, entries: I)
    where
        I: IntoIterator<Item = T>,
    {
        self.entries = entries.into_iter().collect();
        self.cursor = self.entries.len();
    }
}

/// An entry that can be enabled or disabled.
pub trait HasEnabled {
    /// Return the enabled flag.
    fn is_enabled(&self) -> bool;

    /// Set the enabled flag.
    fn set_enabled(&mut self, enabled: bool);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct Entry {
        value: i32,
        enabled: bool,
    }

    impl Entry {
        fn new(value: i32) -> Self {
            Self {
                value,
                enabled: true,
            }
        }
    }

    impl HasEnabled for Entry {
        fn is_enabled(&self) -> bool {
            self.enabled
        }

        fn set_enabled(&mut self, enabled: bool) {
            self.enabled = enabled;
        }
    }

    #[test]
    fn new_history_is_empty() {
        let history = HistoryStack::<Entry>::new();
        assert!(history.is_empty());
        assert_eq!(history.len(), 0);
        assert_eq!(history.cursor(), 0);
        assert!(!history.can_undo());
        assert!(!history.can_redo());
        assert!(history.current().is_none());
    }

    #[test]
    fn push_applies_entries() {
        let mut history = HistoryStack::new();
        assert_eq!(history.push(Entry::new(1)), 0);
        assert_eq!(history.push(Entry::new(2)), 1);
        assert_eq!(history.cursor(), 2);
        assert_eq!(history.applied_len(), 2);
        assert_eq!(history.redo_len(), 0);
        assert_eq!(history.current().map(|e| e.value), Some(2));
        assert_eq!(
            history
                .applied()
                .iter()
                .map(|e| e.value)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[test]
    fn undo_and_redo_move_the_cursor() {
        let mut history = HistoryStack::new();
        history.push(Entry::new(1));
        history.push(Entry::new(2));

        assert_eq!(history.undo().map(|e| e.value), Some(2));
        assert_eq!(history.cursor(), 1);
        assert_eq!(history.applied().len(), 1);
        assert_eq!(history.redo_len(), 1);
        assert!(history.can_undo());
        assert!(history.can_redo());

        assert_eq!(history.undo().map(|e| e.value), Some(1));
        assert_eq!(history.cursor(), 0);
        assert!(!history.can_undo());
        assert!(history.can_redo());

        assert_eq!(history.undo(), None);
        assert_eq!(history.redo().map(|e| e.value), Some(1));
        assert_eq!(history.redo().map(|e| e.value), Some(2));
        assert_eq!(history.redo(), None);
    }

    #[test]
    fn push_after_undo_discards_redo_branch() {
        let mut history = HistoryStack::new();
        history.push(Entry::new(1));
        history.push(Entry::new(2));
        history.undo();
        assert_eq!(history.len(), 2);
        assert_eq!(history.redo_len(), 1);

        history.push(Entry::new(3));
        assert_eq!(history.len(), 2);
        assert_eq!(history.redo_len(), 0);
        assert_eq!(
            history
                .applied()
                .iter()
                .map(|e| e.value)
                .collect::<Vec<_>>(),
            vec![1, 3]
        );
    }

    #[test]
    fn pending_entries_are_visible() {
        let mut history = HistoryStack::new();
        history.push(Entry::new(1));
        history.push(Entry::new(2));
        history.push(Entry::new(3));
        history.undo();
        history.undo();

        assert_eq!(
            history
                .pending()
                .iter()
                .map(|e| e.value)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(history.current().map(|e| e.value), Some(1));
    }

    #[test]
    fn set_enabled_only_changes_applied_entries() {
        let mut history = HistoryStack::new();
        history.push(Entry::new(1));
        history.push(Entry::new(2));
        history.undo();

        assert!(history.set_enabled(0, false));
        assert!(!history.applied()[0].enabled);
        assert!(!history.set_enabled(1, false));
        assert!(!history.set_enabled(5, false));
    }

    #[test]
    fn remove_applied_entry_updates_cursor() {
        let mut history = HistoryStack::new();
        history.push(Entry::new(1));
        history.push(Entry::new(2));
        history.push(Entry::new(3));
        history.undo();

        let removed = history.remove_applied(1).unwrap();
        assert_eq!(removed.value, 2);
        assert_eq!(history.cursor(), 1);
        assert_eq!(
            history
                .applied()
                .iter()
                .map(|e| e.value)
                .collect::<Vec<_>>(),
            vec![1]
        );
        assert_eq!(
            history
                .pending()
                .iter()
                .map(|e| e.value)
                .collect::<Vec<_>>(),
            vec![3]
        );
        assert!(history.remove_applied(1).is_none());
    }

    #[test]
    fn toggle_only_changes_applied_entries() {
        let mut history = HistoryStack::new();
        history.push(Entry::new(1));
        history.push(Entry::new(2));
        history.undo();

        assert!(history.toggle(0));
        assert!(!history.applied()[0].enabled);
        assert!(history.toggle(0));
        assert!(history.applied()[0].enabled);
        assert!(!history.toggle(1));
        assert!(!history.toggle(9));
    }

    #[test]
    fn move_applied_keeps_the_cursor_and_redo_branch() {
        let mut history = HistoryStack::new();
        history.push(Entry::new(1));
        history.push(Entry::new(2));
        history.push(Entry::new(3));
        history.undo();

        // Applied entries are [1, 2]; entry 3 stays redoable.
        assert!(history.move_applied(0, 1));
        assert_eq!(
            history
                .applied()
                .iter()
                .map(|e| e.value)
                .collect::<Vec<_>>(),
            vec![2, 1]
        );
        assert_eq!(history.cursor(), 2);
        assert_eq!(
            history
                .pending()
                .iter()
                .map(|e| e.value)
                .collect::<Vec<_>>(),
            vec![3]
        );

        assert!(!history.move_applied(0, 0));
        assert!(!history.move_applied(2, 0));
        assert!(!history.move_applied(0, 2));
    }

    #[test]
    fn history_serializes_with_its_cursor() {
        let mut history = HistoryStack::new();
        history.push(Entry::new(1));
        history.push(Entry::new(2));
        history.undo();

        let json = serde_json::to_string(&history).unwrap();
        let decoded: HistoryStack<Entry> = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, history);
        assert_eq!(decoded.cursor(), 1);
        assert_eq!(decoded.redo_len(), 1);
    }

    #[test]
    fn clear_and_replace_work() {
        let mut history = HistoryStack::new();
        history.push(Entry::new(1));
        history.push(Entry::new(2));
        history.clear();
        assert!(history.is_empty());
        assert_eq!(history.cursor(), 0);

        history.replace_all([Entry::new(7), Entry::new(8)]);
        assert_eq!(history.applied_len(), 2);
        assert_eq!(history.current().map(|e| e.value), Some(8));
        assert!(!history.can_redo());
    }

    #[test]
    fn clear_redo_keeps_applied_entries() {
        let mut history = HistoryStack::new();
        history.push(Entry::new(1));
        history.push(Entry::new(2));
        history.undo();

        history.clear_redo();
        assert_eq!(history.len(), 1);
        assert_eq!(history.redo_len(), 0);
        assert_eq!(history.current().map(|e| e.value), Some(1));
    }
}
