//! Bounded Undo/Redo snapshot history for editing the renaming method pipeline.
//!
//! Intentionally separate from `core::undo::UndoStore` (which journals filesystem mutations).

use super::types::MethodNode;

const DEFAULT_MAX_DEPTH: usize = 64;

/// In-memory Undo/Redo stack for `Vec<MethodNode>` edits.
#[derive(Debug, Clone)]
pub struct PipelineHistory {
    undo_stack: Vec<Vec<MethodNode>>,
    redo_stack: Vec<Vec<MethodNode>>,
    max_depth: usize,
}

impl Default for PipelineHistory {
    fn default() -> Self {
        Self::with_max_depth(DEFAULT_MAX_DEPTH)
    }
}

impl PipelineHistory {
    #[must_use]
    pub fn with_max_depth(max_depth: usize) -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            max_depth: max_depth.max(1),
        }
    }

    #[inline]
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[inline]
    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    #[inline]
    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    #[inline]
    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    /// Saves a pre-mutation snapshot onto the undo stack and invalidates the redo branch.
    pub fn push_snapshot(&mut self, before: &[MethodNode]) {
        if self
            .undo_stack
            .last()
            .is_some_and(|prev| prev.as_slice() == before)
        {
            return;
        }
        if self.undo_stack.len() >= self.max_depth {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(before.to_vec());
        self.redo_stack.clear();
    }

    /// Pops the most recent undo snapshot and pushes `current` onto the redo stack.
    pub fn undo(&mut self, current: Vec<MethodNode>) -> Option<Vec<MethodNode>> {
        let previous = self.undo_stack.pop()?;
        if self.redo_stack.len() >= self.max_depth {
            self.redo_stack.remove(0);
        }
        self.redo_stack.push(current);
        Some(previous)
    }

    /// Non-destructive in-place undo: swaps `current` with the top undo snapshot only when non-empty.
    pub fn undo_in_place(&mut self, current: &mut Vec<MethodNode>) -> bool {
        let Some(previous) = self.undo_stack.pop() else {
            return false;
        };
        let prev_current = std::mem::replace(current, previous);
        if self.redo_stack.len() >= self.max_depth {
            self.redo_stack.remove(0);
        }
        self.redo_stack.push(prev_current);
        true
    }

    /// Pops the most recent redo snapshot and pushes `current` back onto the undo stack.
    pub fn redo(&mut self, current: Vec<MethodNode>) -> Option<Vec<MethodNode>> {
        let next = self.redo_stack.pop()?;
        if self.undo_stack.len() >= self.max_depth {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(current);
        Some(next)
    }

    /// Non-destructive in-place redo: swaps `current` with the top redo snapshot only when non-empty.
    pub fn redo_in_place(&mut self, current: &mut Vec<MethodNode>) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let prev_current = std::mem::replace(current, next);
        if self.undo_stack.len() >= self.max_depth {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(prev_current);
        true
    }

    /// Clears both stacks.
    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }
}
