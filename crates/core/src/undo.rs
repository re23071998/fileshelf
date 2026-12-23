//! Pure in-memory undo/redo history for file manager operations.

use std::collections::VecDeque;
use std::path::PathBuf;

pub const DEFAULT_UNDO_CAPACITY: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoOp {
    Rename { from: PathBuf, to: PathBuf },
    BatchRename { pairs: Vec<(PathBuf, PathBuf)> },
    Copy { created: Vec<PathBuf> },
    Move { pairs: Vec<(PathBuf, PathBuf)> },
    NewItem { path: PathBuf },
    /// Created multiple folders (e.g. advanced folder structure); stores the newly created roots.
    NewItems { paths: Vec<PathBuf> },
    /// Created a new folder and moved `pairs` `(orig, moved)` into it (`New Folder from Selection`).
    GroupIntoFolder {
        folder: PathBuf,
        pairs: Vec<(PathBuf, PathBuf)>,
    },
    /// `(original_path, recycle_bin_path)` pairs recorded from `IFileOperation` post-delete sink.
    Recycle { pairs: Vec<(PathBuf, PathBuf)> },
    /// Selection change in a pane/directory so `Ctrl+Z` / `Ctrl+Y` can restore previous selections.
    Selection {
        pane_id: u64,
        dir: PathBuf,
        before: Vec<PathBuf>,
        before_primary: Option<PathBuf>,
        after: Vec<PathBuf>,
        after_primary: Option<PathBuf>,
    },
}

impl UndoOp {
    /// Human-readable short action label for menus (e.g. `"Rename"`, `"Move"`).
    pub fn label(&self) -> &'static str {
        match self {
            UndoOp::Rename { .. } | UndoOp::BatchRename { .. } => "Rename",
            UndoOp::Copy { .. } => "Copy",
            UndoOp::Move { .. } => "Move",
            UndoOp::NewItem { .. } => "New Item",
            UndoOp::NewItems { .. } => "New Folders",
            UndoOp::GroupIntoFolder { .. } => "New Folder from Selection",
            UndoOp::Recycle { .. } => "Delete",
            UndoOp::Selection { .. } => "Selection",
        }
    }
}

#[derive(Clone, Debug)]
pub struct UndoStack {
    undo: VecDeque<UndoOp>,
    redo: Vec<UndoOp>,
    capacity: usize,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_UNDO_CAPACITY)
    }
}

impl UndoStack {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            capacity: capacity.max(1),
        }
    }

    /// Record a newly executed user operation; clears the redo stack.
    pub fn push(&mut self, op: UndoOp) {
        self.redo.clear();
        self.push_undo_only(op);
    }

    /// Push onto the undo stack without clearing redo (used when re-applying a redone op).
    pub fn push_undo_only(&mut self, op: UndoOp) {
        if self.undo.len() >= self.capacity {
            self.undo.pop_front();
        }
        self.undo.push_back(op);
    }

    pub fn push_redo(&mut self, op: UndoOp) {
        if self.redo.len() >= self.capacity {
            self.redo.remove(0);
        }
        self.redo.push(op);
    }

    pub fn pop_undo(&mut self) -> Option<UndoOp> {
        self.undo.pop_back()
    }

    pub fn pop_redo(&mut self) -> Option<UndoOp> {
        self.redo.pop()
    }

    pub fn peek_undo(&self) -> Option<&UndoOp> {
        self.undo.back()
    }

    pub fn peek_redo(&self) -> Option<&UndoOp> {
        self.redo.last()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_clears_redo_and_respects_capacity() {
        let mut stack = UndoStack::with_capacity(2);
        let op1 = UndoOp::NewItem {
            path: PathBuf::from(r"C:\a"),
        };
        let op2 = UndoOp::NewItem {
            path: PathBuf::from(r"C:\b"),
        };
        let op3 = UndoOp::NewItem {
            path: PathBuf::from(r"C:\c"),
        };

        stack.push(op1.clone());
        stack.push(op2.clone());
        assert_eq!(stack.peek_undo(), Some(&op2));

        let undone = stack.pop_undo().unwrap();
        stack.push_redo(undone);
        assert!(stack.can_redo());

        // Pushing a new op clears redo.
        stack.push(op3.clone());
        assert!(!stack.can_redo());
        assert_eq!(stack.pop_undo(), Some(op3));
        assert_eq!(stack.pop_undo(), Some(op1));
        assert!(!stack.can_undo());
    }

    #[test]
    fn capacity_evicts_oldest_entry() {
        let mut stack = UndoStack::with_capacity(2);
        stack.push(UndoOp::NewItem {
            path: PathBuf::from("1"),
        });
        stack.push(UndoOp::NewItem {
            path: PathBuf::from("2"),
        });
        stack.push(UndoOp::NewItem {
            path: PathBuf::from("3"),
        });
        assert_eq!(
            stack.pop_undo(),
            Some(UndoOp::NewItem {
                path: PathBuf::from("3")
            })
        );
        assert_eq!(
            stack.pop_undo(),
            Some(UndoOp::NewItem {
                path: PathBuf::from("2")
            })
        );
        assert_eq!(stack.pop_undo(), None);
    }
}
