//! The text of a failure, which shows no value that is not public
//! (secrets.md, section 7).
//!
//! An operation and a machine get values without their levels: only the
//! engine knows which arguments of a step are public. So a text that quotes
//! something keeps the quote apart from its own words. [`Message`] is such a
//! text. Its parts are
//!
//! - **stated**: the literal text of [`say!`](crate::say), a number, and a value that
//!   the author of the message judged, with [`Quote`] or [`public`];
//! - **subjects**: paths and program names that are public arguments.
//!   A private step hides these even when their own level is public.
//! - **quoted**: everything else, such as a `String` from `format!`, what a
//!   program printed, or the text of an error of the system.
//!
//! No event, record or result takes a [`Message`]. They take a [`Shown`],
//! and the engine makes it with [`Message::shown`] from the level of the
//! step. A quoted part is then text only if everything that the step gave is
//! public. A new message is therefore redacted until its author says what a
//! quote is.

use std::fmt::{self, Display};
use std::ops::Deref;

use crate::diag::Code;
use crate::engine::Level;

/// What stands in the place of a part that is not shown.
pub const REDACTED: &str = "<redacted>";

/// A text for people that can be shown: it quotes no value that is not
/// public.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Shown(String);

impl From<&'static str> for Shown {
    /// The words of the program.
    fn from(text: &'static str) -> Shown {
        Shown(text.to_owned())
    }
}

impl Deref for Shown {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl Display for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a step must hide in a message.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A quote whose level is unknown.
    Unknown,
    /// A public argument covered by `sensitive: true` only.
    Subject,
}

/// A text for people that can quote a value whose level is not known.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Message {
    text: String,
    /// Byte ranges in order, including those in nested messages.
    quotes: Vec<(usize, usize, Kind)>,
}

impl Message {
    /// Makes a message of `text`, whose holes `{}` take `pieces`. The macro
    /// [`say!`](crate::say) checks their number when it is compiled.
    pub fn compose(text: &'static str, pieces: &[&dyn Say]) -> Message {
        let mut message = Message::default();
        let mut words = text.split('{');
        message.state(words.next().unwrap_or_default());
        // The other half of the hole is before the words.
        for (words, piece) in words.zip(pieces) {
            piece.say(&mut message);
            message.state(words.strip_prefix('}').unwrap_or(words));
        }
        message
    }

    /// Adds a text that can be shown.
    fn state(&mut self, text: &str) {
        self.text.push_str(text);
    }

    /// Adds a text whose level is not known.
    fn quote(&mut self, text: &str) {
        let start = self.text.len();
        self.text.push_str(text);
        if !text.is_empty() {
            self.quotes.push((start, self.text.len(), Kind::Unknown));
        }
    }

    /// Adds `more` at the end.
    pub fn push(&mut self, more: impl Into<Message>) {
        more.into().say(self);
    }

    /// The text for a step. `level` is the highest level of what the step
    /// gave: the quoted parts are shown only if it is public.
    pub fn shown(&self, level: Level) -> Shown {
        self.for_step(level, false)
    }

    /// The result fields alone can be sensitive without hiding public
    /// subjects. A private step or enclosing module hides both.
    pub(crate) fn for_step(&self, level: Level, private: bool) -> Shown {
        if level.is_public() && !private {
            return Shown(self.text.clone());
        }
        let mut shown = String::new();
        let mut from = 0;
        for (start, end, kind) in &self.quotes {
            if *kind == Kind::Subject && !private {
                continue;
            }
            shown.push_str(&self.text[from..*start]);
            shown.push_str(REDACTED);
            from = *end;
        }
        shown.push_str(&self.text[from..]);
        Shown(shown)
    }

    /// Whether the text contains `part`, also in what it quotes.
    pub fn contains(&self, part: &str) -> bool {
        self.text.contains(part)
    }
}

/// A message can travel through [`std::io`] inside an error, as a
/// [`Failure`](crate::host::Failure) does. A hole of [`say!`](crate::say) takes it out.
impl std::error::Error for Message {}

impl Display for Message {
    /// Writes the whole text. What takes the result as a `String` quotes it
    /// again, so it stays redacted.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl From<&'static str> for Message {
    /// The words of the program.
    fn from(text: &'static str) -> Message {
        Shown::from(text).into()
    }
}

impl From<String> for Message {
    /// A text that can quote anything.
    fn from(text: String) -> Message {
        let quotes = if text.is_empty() {
            Vec::new()
        } else {
            vec![(0, text.len(), Kind::Unknown)]
        };
        Message { text, quotes }
    }
}

impl From<Shown> for Message {
    fn from(text: Shown) -> Message {
        Message {
            text: text.0,
            quotes: Vec::new(),
        }
    }
}

/// The text of `value`. One function for every type keeps the programs
/// small.
fn text_of(value: &dyn Display) -> String {
    value.to_string()
}

/// What can stand in a hole of [`say!`](crate::say).
pub trait Say {
    /// Adds itself to `message`.
    fn say(&self, message: &mut Message);
}

impl<T: Say + ?Sized> Say for &T {
    fn say(&self, message: &mut Message) {
        (**self).say(message);
    }
}

impl Say for str {
    fn say(&self, message: &mut Message) {
        message.quote(self);
    }
}

impl Say for String {
    fn say(&self, message: &mut Message) {
        message.quote(self);
    }
}

impl Say for Message {
    fn say(&self, message: &mut Message) {
        let before = message.text.len();
        message.text.push_str(&self.text);
        let quotes = self.quotes.iter();
        message
            .quotes
            .extend(quotes.map(|(start, end, kind)| (before + start, before + end, *kind)));
    }
}

impl Say for Shown {
    fn say(&self, message: &mut Message) {
        message.state(self);
    }
}

impl Say for std::io::Error {
    /// The text of an error of the operating system is one of a fixed list.
    /// An error that was made from a [`Message`] says it. Any other error can
    /// quote what it is about.
    fn say(&self, message: &mut Message) {
        let inside = self.get_ref().and_then(|e| e.downcast_ref::<Message>());
        if let Some(inside) = inside {
            inside.say(message);
        } else if self.raw_os_error().is_some() {
            message.state(&self.to_string());
        } else {
            message.quote(&self.to_string());
        }
    }
}

/// Numbers and codes. No argument that accepts a secret takes a number
/// (operations.md).
macro_rules! say_as_text {
    ($($ty:ty),*) => {$(
        impl Say for $ty {
            fn say(&self, message: &mut Message) {
                message.state(&text_of(self));
            }
        }
    )*};
}

say_as_text!(i32, i64, u16, u32, u64, usize, Code);

/// A quote that says of itself whether it can be shown.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Quote(Option<String>);

impl Quote {
    /// Quotes `text` if `public`, and nothing of it otherwise.
    pub fn new(text: impl Display, public: bool) -> Quote {
        Quote(public.then(|| text_of(&text)))
    }

    /// The quote, or `instead` if it cannot be shown.
    pub fn or(self, instead: &'static str) -> Shown {
        self.0.map_or_else(|| Shown::from(instead), Shown)
    }
}

impl Say for Quote {
    fn say(&self, message: &mut Message) {
        message.state(self.0.as_deref().unwrap_or(REDACTED));
    }
}

impl From<Quote> for Shown {
    fn from(quote: Quote) -> Shown {
        quote.or(REDACTED)
    }
}

/// A public argument such as a path. Only the engine knows whether a
/// step or an enclosing module hides the subject (secrets.md, section 7.1).
pub(crate) fn subject(text: impl Display) -> Message {
    let text = text_of(&text);
    let mut message = Message::default();
    if !text.is_empty() {
        message.quotes.push((0, text.len(), Kind::Subject));
    }
    message.text = text;
    message
}

/// Says that `text` is public even in a private step, such as the name
/// of the operation or the source position.
pub fn public(text: impl Display) -> Quote {
    Quote::new(text, true)
}

/// The number of holes `{}` of the text of [`say!`](crate::say).
///
/// # Panics
///
/// If the text has another brace: a hole has no name and no format.
pub const fn holes(text: &str) -> usize {
    let bytes = text.as_bytes();
    let (mut count, mut i) = (0, 0);
    while i < bytes.len() {
        if bytes[i] == b'{' {
            assert!(
                i + 1 < bytes.len() && bytes[i + 1] == b'}',
                "a hole of say! has no name and no format"
            );
            count += 1;
            i += 1;
        } else {
            assert!(bytes[i] != b'}', "a hole of say! has two braces");
        }
        i += 1;
    }
    count
}

/// Makes a [`Message`] from a literal text with a hole `{}` for each value.
/// The words are stated. A value says of itself whether it is ([`Say`]), so
/// a plain `str` or `String` stays redacted in a step with a value that is
/// not public:
///
/// ```
/// use rcl_rt::engine::Level;
/// use rcl_rt::message::{Quote, public};
/// use rcl_rt::say;
///
/// let message = say!("cannot read {}: {}", public("/etc/app"), "denied".to_owned());
/// assert_eq!(&*message.shown(Level::Public), "cannot read /etc/app: denied");
/// assert_eq!(&*message.shown(Level::Sensitive), "cannot read /etc/app: <redacted>");
///
/// let name = Quote::new("tool", false);
/// let message = say!("{} ended with the exit code {}", name.or("the program"), 3);
/// assert_eq!(&*message.shown(Level::Public), "the program ended with the exit code 3");
/// ```
///
/// A hole without a value does not compile:
///
/// ```compile_fail
/// rcl_rt::say!("cannot read {}");
/// ```
#[macro_export]
macro_rules! say {
    ($text:literal $(, $piece:expr)* $(,)?) => {{
        const _: () = assert!(
            $crate::message::holes($text) == <[&str]>::len(&[$(stringify!($piece)),*]),
            "say! needs one value for each hole",
        );
        $crate::message::Message::compose($text, &[$(&$piece as &dyn $crate::message::Say),*])
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quote_without_a_level_is_redacted() {
        let secret = "s3cr3t".to_owned();
        for (name, message) in [
            ("a text", Message::from(format!("no {secret} here"))),
            ("a hole", say!("no {} here", secret)),
            ("a slice", say!("no {} here", secret.as_str())),
            ("a message in a message", say!("no: {}", say!("{}", secret))),
            (
                "an error with a text",
                say!("no: {}", std::io::Error::other(secret.clone())),
            ),
        ] {
            assert!(message.contains("s3cr3t"), "{name}");
            for level in [Level::Marked, Level::Sensitive] {
                let shown = message.shown(level);
                assert!(!shown.contains("s3cr3t"), "{name}: {shown}");
                assert!(shown.contains(REDACTED), "{name}: {shown}");
            }
        }
    }

    #[test]
    fn nested_subjects_are_hidden_only_by_a_private_step() {
        let cause = say!(
            "cannot copy {} to {}: {}",
            subject("é"),
            subject("b"),
            "detail"
        );
        let message = say!("{}: {}", public("file"), std::io::Error::other(cause));
        assert_eq!(
            &*message.shown(Level::Public),
            "file: cannot copy é to b: detail"
        );
        assert_eq!(
            &*message.shown(Level::Sensitive),
            "file: cannot copy é to b: <redacted>"
        );
        for level in [Level::Public, Level::Marked, Level::Sensitive] {
            assert_eq!(
                &*message.for_step(level, true),
                "file: cannot copy <redacted> to <redacted>: <redacted>"
            );
        }
    }

    #[test]
    fn a_judged_quote_keeps_its_judgment() {
        for (message, public, sensitive) in [
            (say!("a {} b", Quote::new("x", true)), "a x b", "a x b"),
            (
                say!("a {} b", Quote::new("x", false)),
                "a <redacted> b",
                "a <redacted> b",
            ),
            (
                say!("{} b", Quote::new("x", false).or("it")),
                "it b",
                "it b",
            ),
            (say!("{}{}", 1, Code::TIMEOUT), "1RCL5003", "1RCL5003"),
            (
                say!("e: {}", std::io::Error::from_raw_os_error(2)),
                "e: No such file or directory (os error 2)",
                "e: No such file or directory (os error 2)",
            ),
            (
                say!("e: {}", std::io::Error::other(say!("no {}", 7))),
                "e: no 7",
                "e: no 7",
            ),
            ("words".into(), "words", "words"),
            (
                say!("{}{} \u{e9} {}", "\u{fc}", "x", say!("{}: {}", 1, "y")),
                "\u{fc}x \u{e9} 1: y",
                "<redacted><redacted> \u{e9} 1: <redacted>",
            ),
            (say!("[{}]", ""), "[]", "[]"),
            (String::new().into(), "", ""),
        ] {
            assert_eq!(&*message.shown(Level::Public), public);
            assert_eq!(&*message.shown(Level::Sensitive), sensitive);
        }
    }
}
