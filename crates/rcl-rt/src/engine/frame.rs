//! Frames: the variables that an expression can read.

use crate::value::Value;

/// The variables of one sequence: parameters, values, results. The checker
/// gives every variable a depth and a slot. A frame knows its own depth from
/// the frame of the entry scenario, for the events; a variable is found by
/// the depth outward from the frame of the expression that reads it.
#[derive(Debug)]
pub struct Frame<'p> {
    parent: Option<&'p Frame<'p>>,
    depth: usize,
    slots: Vec<Value>,
    // Allocated only for a frame with omitted parameters. A supplied
    // value can equal its default, even when both are null.
    defaulted: Vec<bool>,
}

impl Frame<'static> {
    /// The frame of the entry scenario, with `slots` slots that are Missing.
    pub fn root(slots: usize) -> Frame<'static> {
        Frame {
            parent: None,
            depth: 0,
            slots: vec![Value::MISSING; slots],
            defaulted: Vec::new(),
        }
    }
}

impl<'p> Frame<'p> {
    /// A frame inside `parent`, one level deeper.
    pub fn child(parent: &'p Frame<'p>, slots: usize) -> Frame<'p> {
        Frame {
            parent: Some(parent),
            depth: parent.depth + 1,
            slots: vec![Value::MISSING; slots],
            defaulted: Vec::new(),
        }
    }

    /// The depth of this frame from the frame of the entry scenario, which
    /// has depth 0.
    pub fn depth(&self) -> usize {
        self.depth
    }

    fn outer(&self, depth: usize) -> &Frame<'_> {
        let mut frame = self;
        for _ in 0..depth {
            frame = frame
                .parent
                .unwrap_or_else(|| panic!("no frame is {depth} levels outward"));
        }
        frame
    }

    /// The variable at `slot` of the frame `depth` levels outward from this
    /// one: 0 is this frame, 1 is the frame around it. A slot that holds
    /// nothing yet is Missing.
    ///
    /// # Panics
    ///
    /// If fewer than `depth` frames are around this one, or `slot` is
    /// outside its frame. The checker gives only places that exist.
    pub fn get(&self, depth: usize, slot: usize) -> &Value {
        &self.outer(depth).slots[slot]
    }

    /// The caller's argument before defaults. A missing argument stays
    /// Missing after its parameter has acquired a default.
    pub fn argument(&self, depth: usize, slot: usize) -> Value {
        let frame = self.outer(depth);
        if frame.defaulted.get(slot) == Some(&true) {
            Value::MISSING
        } else {
            frame.slots[slot].clone()
        }
    }

    /// Stores the value of an omitted parameter.
    pub(super) fn set_default(&mut self, slot: usize, value: Value) {
        self.defaulted.resize(self.slots.len(), false);
        self.defaulted[slot] = true;
        self.slots[slot] = value;
    }

    /// Stores a value in a slot of this frame.
    pub fn set(&mut self, slot: usize, value: Value) {
        if let Some(flag) = self.defaulted.get_mut(slot) {
            *flag = false;
        }
        self.slots[slot] = value;
    }

    /// The slots of this frame.
    pub fn slots(&self) -> &[Value] {
        &self.slots
    }
}
