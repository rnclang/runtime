//! Frames: the variables that an expression can read.

use crate::value::Value;

/// The variables of one sequence: parameters, values, results. The checker
/// gives every variable a depth and a slot. The depth counts the frames from
/// the frame of the entry scenario, which has depth 0.
#[derive(Debug)]
pub struct Frame<'p> {
    parent: Option<&'p Frame<'p>>,
    depth: usize,
    slots: Vec<Value>,
}

impl Frame<'static> {
    /// The frame of the entry scenario, with `slots` slots that are Missing.
    pub fn root(slots: usize) -> Frame<'static> {
        Frame {
            parent: None,
            depth: 0,
            slots: vec![Value::MISSING; slots],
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
        }
    }

    /// The depth of this frame.
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// The variable at `depth` and `slot`. A slot that holds nothing yet is
    /// Missing.
    ///
    /// # Panics
    ///
    /// If `depth` is deeper than this frame or `slot` is outside its frame.
    /// The checker gives only places that exist.
    pub fn get(&self, depth: usize, slot: usize) -> &Value {
        let mut frame = self;
        while frame.depth > depth {
            frame = frame.parent.expect("a frame above depth 0 has a parent");
        }
        assert_eq!(frame.depth, depth, "no frame has the depth {depth}");
        &frame.slots[slot]
    }

    /// Stores a value in a slot of this frame.
    pub fn set(&mut self, slot: usize, value: Value) {
        self.slots[slot] = value;
    }

    /// The slots of this frame.
    pub fn slots(&self) -> &[Value] {
        &self.slots
    }
}
