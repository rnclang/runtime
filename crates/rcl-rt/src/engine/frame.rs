//! Frames: the variables that an expression can read.

use crate::value::Value;

/// The variables of a run of a sequence (parameters, values, results), or
/// of an execution of a step (the names of `each` and `result`). The
/// generator gives every variable a depth and a slot; a variable is found
/// by the depth outward from the frame of the expression that reads it
/// (design/runtime.md, section 13.3).
#[derive(Clone, Debug)]
pub struct Frame<'p> {
    parent: Option<&'p Frame<'p>>,
    slots: Vec<Value>,
    // Allocated only for a frame with omitted parameters. A supplied
    // value can equal its default, even when both are null.
    defaulted: Vec<bool>,
}

impl Frame<'static> {
    /// A frame without a frame around it, with `slots` slots that are
    /// Missing: the frame of the entry scenario or of a module.
    pub fn root(slots: usize) -> Frame<'static> {
        Frame {
            parent: None,
            slots: vec![Value::MISSING; slots],
            defaulted: Vec::new(),
        }
    }
}

impl<'p> Frame<'p> {
    /// A frame inside `parent`, with `slots` slots that are Missing.
    pub fn child(parent: &'p Frame<'p>, slots: usize) -> Frame<'p> {
        Frame {
            parent: Some(parent),
            slots: vec![Value::MISSING; slots],
            defaulted: Vec::new(),
        }
    }

    /// The number of frames around this one.
    pub(super) fn depth(&self) -> usize {
        self.parent.map_or(0, |parent| parent.depth() + 1)
    }

    /// A copy of the values of this frame, without the frames around it.
    pub(super) fn values(&self) -> Frame<'static> {
        Frame {
            parent: None,
            slots: self.slots.clone(),
            defaulted: self.defaulted.clone(),
        }
    }

    /// The values of this frame and of the `count` frames around it, the
    /// outermost one first.
    pub(super) fn layers(&self, count: usize) -> Vec<Frame<'static>> {
        let mut out = Vec::with_capacity(count + 1);
        let mut frame = Some(self);
        while let Some(f) = frame.filter(|_| out.len() <= count) {
            out.push(f.values());
            frame = f.parent;
        }
        out.reverse();
        out
    }

    /// This frame with its values inside `parent`.
    pub(super) fn inside<'q>(&self, parent: Option<&'q Frame<'q>>) -> Frame<'q> {
        Frame {
            parent,
            slots: self.slots.clone(),
            defaulted: self.defaulted.clone(),
        }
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
