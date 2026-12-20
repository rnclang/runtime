//! Text templates, fragment insertions and sections (language.md, section 22).
//!
//! Margins, folding and chomping use the lines of the source. The caller
//! supplies the result of that work, preserving the breaks around a
//! fragment line and indicating whether the line still has its final LF.
//! Only the removal of an empty fragment line depends on runtime values.

use crate::value::Value;

/// The two results of evaluating a section. Only a direct insertion of
/// the section uses its separator. Other expressions get just the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    /// One string for each iteration whose guard passed.
    pub texts: Value,
    /// Evaluated once, after the last text, even for an empty section.
    pub separator: Value,
}

/// Evaluate a section in iteration order. The callback evaluates the
/// guard first and returns `None` if it is false. A section without
/// `each` has one iteration. Both callbacks share the caller's context.
///
/// # Errors
///
/// The first error of a guard, a text or the separator. An earlier error
/// prevents evaluation of later expressions.
pub fn section<C, I, E>(
    context: &mut C,
    items: I,
    mut text: impl FnMut(&mut C, I::Item) -> Result<Option<Value>, E>,
    separator: impl FnOnce(&mut C) -> Result<Value, E>,
) -> Result<Section, E>
where
    I: IntoIterator,
{
    let mut texts = Vec::new();
    for item in items {
        if let Some(value) = text(context, item)? {
            texts.push(value);
        }
    }
    Ok(Section {
        texts: Value::list(texts),
        separator: separator(context)?,
    })
}

/// A rendered block literal or template file under construction.
/// All input is already text. A dollar sign in it stays a dollar sign.
#[derive(Debug, Default)]
pub struct Block {
    output: String,
}

impl Block {
    /// Append literal text or the text form of a scalar insertion.
    pub fn push(&mut self, text: &str) {
        self.output.push_str(text);
    }

    /// Append the text form of one value in a formatted block.
    ///
    /// # Panics
    ///
    /// The checked value must have a scalar text form.
    pub fn scalar(&mut self, value: &Value) {
        assert!(
            crate::ops::write_text(&mut self.output, value),
            "a scalar insertion"
        );
    }

    /// Replace one fragment line. `indent` is the part of its indentation
    /// after the margin. `line_feed` says whether the source line has a
    /// line feed after chomping. A template file keeps its original ending.
    ///
    /// Pass the separator only for a direct reference to a section.
    /// A list expression, including a transformation of the same section,
    /// uses a line feed.
    ///
    /// # Panics
    ///
    /// The checker guarantees a list of strings and a string separator.
    pub fn fragments(
        &mut self,
        indent: &str,
        texts: &Value,
        separator: Option<&Value>,
        line_feed: bool,
    ) {
        let texts = texts.as_list().expect("a fragment insertion needs a list");
        if texts.is_empty() {
            // Drop this line's LF. When it had none, drop the preceding
            // LF instead. This also handles consecutive empty insertions.
            if !line_feed && self.output.ends_with('\n') {
                self.output.pop();
            }
            return;
        }
        let separator =
            separator.map_or("\n", |s| s.as_str().expect("a section separator is text"));
        let mut start = true;
        for (i, text) in texts.iter().enumerate() {
            if i != 0 {
                start = self.indented(indent, separator, start);
            }
            let s = text.as_str().expect("each fragment is text");
            start = self.indented(indent, s.strip_suffix('\n').unwrap_or(s), start);
        }
        if line_feed {
            self.output.push('\n');
        }
    }

    // Keep the start of a line across parts. A separator can span lines,
    // start in the middle of one, or join two texts without a break.
    fn indented(&mut self, indent: &str, part: &str, mut start: bool) -> bool {
        for line in part.split_inclusive('\n') {
            if start && line != "\n" {
                self.output.push_str(indent);
            }
            self.output.push_str(line);
            start = line.ends_with('\n');
        }
        start
    }

    /// Finish without trimming line feeds that came from an insertion.
    pub fn finish(self) -> Value {
        Value::string(self.output)
    }
}
