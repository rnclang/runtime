//! The functions of the group "Regular expressions" of `functions.yaml`
//! (values.md, section 14).
//!
//! A pattern is parsed against the subset of values.md, section 14.1, by
//! the parser of this module, and then translated for the crate
//! `regex-lite`. The translation spells out every character, class and
//! flag, so no default of the library decides a result: a character is
//! `\x{..}`, `\d`, `\w`, `\s` and `.` become explicit classes, and the flag
//! `i` adds the other case of each ASCII letter. A pattern outside the
//! subset is `RCL4011`, also when `regex-lite` would accept it.

use regex_lite::{Captures, Regex, RegexBuilder};

use crate::diag::{Code, EvalError, Pos};
use crate::value::Value;

/// A pattern of the subset, compiled.
#[derive(Debug)]
pub struct Pattern {
    re: Regex,
    groups: usize,
}

/// Why a pattern cannot be used.
#[derive(Debug, PartialEq, Eq)]
pub enum PatternError {
    /// The pattern is not in the subset: `RCL4011` or, for a constant,
    /// `RCL2310`.
    Invalid(String),
    /// The pattern is in the subset but too large to compile: `RCL4012`.
    TooLarge(String),
}

/// The deepest nesting of groups that the parser accepts. A pattern of
/// 1000 characters, which values.md, section 14.3, requires, nests at most
/// 500 deep.
const MAX_DEPTH: usize = 1000;

/// The limit of the compiled size, in bytes, for `regex-lite`.
const SIZE_LIMIT: usize = 64 << 20;

/// The largest product of the counts of nested counted repetitions
/// (values.md, section 14.1), as in RE2.
const MAX_REPEAT: u32 = 1000;

impl Pattern {
    /// Parses a pattern of the subset and compiles it.
    pub fn new(pattern: &str) -> Result<Pattern, PatternError> {
        let (translated, groups) = translate(pattern)?;
        let re = RegexBuilder::new(&translated)
            .nest_limit(u32::try_from(4 * MAX_DEPTH).expect("the limit fits"))
            .size_limit(SIZE_LIMIT)
            .build()
            .map_err(|e| PatternError::TooLarge(e.to_string()))?;
        debug_assert_eq!(re.captures_len(), groups + 1);
        Ok(Pattern { re, groups })
    }

    /// The number of groups with a number.
    pub fn groups(&self) -> usize {
        self.groups
    }
}

// ---------------------------------------------------------------------------
// Parsing and translation

/// A set of code points as sorted ranges that neither overlap nor touch.
type Set = Vec<(u32, u32)>;

const DIGITS: &[(u32, u32)] = &[(0x30, 0x39)];
const WORD: &[(u32, u32)] = &[(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)];
const SPACE: &[(u32, u32)] = &[(0x09, 0x0A), (0x0C, 0x0D), (0x20, 0x20)];
const MAX: u32 = 0x10FFFF;

fn normalize(mut set: Set) -> Set {
    set.sort_unstable();
    let mut out: Set = Vec::with_capacity(set.len());
    for (lo, hi) in set {
        match out.last_mut() {
            Some(last) if lo <= last.1.saturating_add(1) => last.1 = last.1.max(hi),
            _ => out.push((lo, hi)),
        }
    }
    out
}

fn complement(set: &[(u32, u32)]) -> Set {
    let mut out = Vec::new();
    let mut next = 0;
    for &(lo, hi) in set {
        if lo > next {
            out.push((next, lo - 1));
        }
        next = hi + 1;
    }
    if next <= MAX {
        out.push((next, MAX));
    }
    out
}

/// The set with both cases of every ASCII letter in it.
fn fold(set: Set) -> Set {
    let mut out = set.clone();
    for &(lo, hi) in &set {
        for (from, to, shift) in [(0x61u32, 0x7Au32, -32i64), (0x41, 0x5A, 32)] {
            let (a, b) = (lo.max(from), hi.min(to));
            if a <= b {
                let move_by = |c: u32| u32::try_from(i64::from(c) + shift).expect("a letter");
                out.push((move_by(a), move_by(b)));
            }
        }
    }
    normalize(out)
}

/// Writes a character as `\x{..}`, which every character can be, so no
/// character has a meaning of its own in `regex-lite`.
fn push_char(out: &mut String, c: u32) {
    out.push_str(&format!("\\x{{{c:X}}}"));
}

/// Writes a set as a class of `regex-lite`. The ends of a range skip the
/// surrogates, which are no characters. An empty set matches nothing: a
/// position is never both a word boundary and not one.
fn push_set(out: &mut String, set: &[(u32, u32)]) {
    let mut ranges = Vec::new();
    for &(lo, hi) in set {
        let lo = if (0xD800..=0xDFFF).contains(&lo) {
            0xE000
        } else {
            lo
        };
        let hi = if (0xD800..=0xDFFF).contains(&hi) {
            0xD7FF
        } else {
            hi
        };
        if lo <= hi {
            ranges.push((lo, hi));
        }
    }
    if ranges.is_empty() {
        out.push_str(r"(?:\b\B)");
        return;
    }
    out.push('[');
    for (lo, hi) in ranges {
        push_char(out, lo);
        if hi > lo {
            out.push('-');
            push_char(out, hi);
        }
    }
    out.push(']');
}

#[derive(Default, Clone, Copy)]
struct Flags {
    i: bool,
    m: bool,
    s: bool,
}

/// What the parser knows about an atom, an item, a sequence or an
/// alternation.
#[derive(Clone, Copy)]
struct Atom {
    /// It can match the empty text.
    nullable: bool,
    /// It is `^`, `$`, `\b` or `\B`.
    assertion: bool,
    /// The largest product of the counts of counted repetitions that nest
    /// in one another inside it; 1 when it has none.
    repeat: u32,
}

impl Atom {
    const PLAIN: Atom = Atom {
        nullable: false,
        assertion: false,
        repeat: 1,
    };
    const ASSERTION: Atom = Atom {
        nullable: true,
        assertion: true,
        repeat: 1,
    };
}

/// What the parser knows about a quantifier.
#[derive(Clone, Copy)]
struct Quantifier {
    /// It allows zero repetitions.
    zero: bool,
    /// It is `?` or `??`.
    optional: bool,
    /// The count of a counted repetition: `m` of `{n,m}`, `n` of `{n}` and
    /// `{n,}`. `*`, `+` and `?` have none.
    count: Option<u32>,
}

/// A member of a class or an escape: one character or a set.
enum Member {
    Char(u32),
    Set(Set),
}

struct Parser<'a> {
    chars: Vec<char>,
    at: usize,
    flags: Flags,
    out: String,
    groups: usize,
    depth: usize,
    pattern: &'a str,
}

fn invalid<T>(why: impl Into<String>) -> Result<T, PatternError> {
    Err(PatternError::Invalid(why.into()))
}

/// Translates a pattern of the subset for `regex-lite`, and counts its
/// groups.
fn translate(pattern: &str) -> Result<(String, usize), PatternError> {
    let mut p = Parser {
        chars: pattern.chars().collect(),
        at: 0,
        flags: Flags::default(),
        out: String::with_capacity(pattern.len() * 8),
        groups: 0,
        depth: 0,
        pattern,
    };
    p.flags()?;
    if p.flags.m {
        p.out.push_str("(?m)");
    }
    p.alternation()?;
    if p.at < p.chars.len() {
        return invalid(format!("{:?} has a ) without its (", p.pattern));
    }
    Ok((p.out, p.groups))
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn peek_at(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek();
        self.at += usize::from(c.is_some());
        c
    }

    /// `(?ims)` at the start of the pattern.
    fn flags(&mut self) -> Result<(), PatternError> {
        if self.peek() != Some('(')
            || self.peek_at(1) != Some('?')
            || !matches!(self.peek_at(2), Some('i' | 'm' | 's'))
        {
            return Ok(());
        }
        let mut at = self.at + 2;
        let mut flags = Flags::default();
        while let Some(c) = self.chars.get(at) {
            match c {
                'i' => flags.i = true,
                'm' => flags.m = true,
                's' => flags.s = true,
                ')' => {
                    self.at = at + 1;
                    self.flags = flags;
                    return Ok(());
                }
                _ => break,
            }
            at += 1;
        }
        invalid("flags are i, m and s, in (?…) at the start of the pattern")
    }

    fn alternation(&mut self) -> Result<Atom, PatternError> {
        let mut all = self.sequence()?;
        while self.peek() == Some('|') {
            self.at += 1;
            self.out.push('|');
            let next = self.sequence()?;
            all.nullable |= next.nullable;
            all.repeat = all.repeat.max(next.repeat);
        }
        Ok(all)
    }

    fn sequence(&mut self) -> Result<Atom, PatternError> {
        let mut all = Atom {
            nullable: true,
            assertion: false,
            repeat: 1,
        };
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let item = self.item()?;
            all.nullable &= item.nullable;
            all.repeat = all.repeat.max(item.repeat);
        }
        Ok(all)
    }

    fn item(&mut self) -> Result<Atom, PatternError> {
        let atom = self.atom()?;
        let Some(q) = self.quantifier()? else {
            return Ok(atom);
        };
        if atom.assertion {
            return invalid("a quantifier follows ^, $, \\b or \\B");
        }
        if atom.nullable && !q.optional {
            return invalid(
                "a quantifier other than ? repeats an item that can match the empty text",
            );
        }
        if matches!(self.peek(), Some('*' | '+' | '?' | '{')) {
            return invalid("a quantifier follows a quantifier");
        }
        // A count of 0 counts as 1, as in RE2: the repetitions around it and
        // inside it still nest in one another.
        let repeat = atom.repeat * q.count.map_or(1, |c| c.max(1));
        if repeat > MAX_REPEAT {
            return invalid(format!(
                "the counts of nested repetitions multiply to {repeat}, more than {MAX_REPEAT}"
            ));
        }
        Ok(Atom {
            nullable: q.zero || atom.nullable,
            assertion: false,
            repeat,
        })
    }

    /// A quantifier after an atom, written to the output.
    fn quantifier(&mut self) -> Result<Option<Quantifier>, PatternError> {
        let start = self.at;
        let (min, optional, count) = match self.peek() {
            Some('*') => (0, false, None),
            Some('+') => (1, false, None),
            Some('?') => (0, true, None),
            Some('{') => {
                self.at += 1;
                let n = self.number()?;
                let m = match self.next() {
                    Some('}') => Some(n),
                    Some(',') if self.peek() == Some('}') => {
                        self.at += 1;
                        None
                    }
                    Some(',') => {
                        let m = self.number()?;
                        if self.next() != Some('}') {
                            return invalid("a repetition {n,m} is not closed");
                        }
                        Some(m)
                    }
                    _ => return invalid("a repetition is {n}, {n,} or {n,m}"),
                };
                if m.is_some_and(|m| m < n) {
                    return invalid("in a repetition {n,m}, n is greater than m");
                }
                // Back to the }, which the step below passes like a *.
                self.at -= 1;
                (n, false, Some(m.unwrap_or(n)))
            }
            _ => return Ok(None),
        };
        self.at += 1;
        if self.peek() == Some('?') {
            self.at += 1;
        }
        let text: String = self.chars[start..self.at].iter().collect();
        self.out.push_str(&text);
        Ok(Some(Quantifier {
            zero: min == 0,
            optional,
            count,
        }))
    }

    /// The number of a repetition, at most 1000.
    fn number(&mut self) -> Result<u32, PatternError> {
        let start = self.at;
        let mut n: u32 = 0;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            n = n.saturating_mul(10).saturating_add(d);
            self.at += 1;
        }
        if self.at == start {
            return invalid("a repetition has no number");
        }
        if n > 1000 {
            return invalid("a number of a repetition is greater than 1000");
        }
        Ok(n)
    }

    fn atom(&mut self) -> Result<Atom, PatternError> {
        let (plain, assertion) = (Atom::PLAIN, Atom::ASSERTION);
        let Some(c) = self.next() else {
            unreachable!("a sequence stops at the end");
        };
        match c {
            '(' => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(PatternError::TooLarge(format!(
                        "groups nest deeper than {MAX_DEPTH}"
                    )));
                }
                if self.peek() == Some('?') {
                    if self.peek_at(1) != Some(':') {
                        return invalid(
                            "(? starts only (?: and the flags at the start of the pattern",
                        );
                    }
                    self.at += 2;
                    self.out.push_str("(?:");
                } else {
                    self.groups += 1;
                    self.out.push('(');
                }
                let inside = self.alternation()?;
                if self.next() != Some(')') {
                    return invalid("a group is not closed");
                }
                self.out.push(')');
                self.depth -= 1;
                Ok(inside)
            }
            '[' => {
                self.class()?;
                Ok(plain)
            }
            '.' => {
                if self.flags.s {
                    push_set(&mut self.out, &[(0, MAX)]);
                } else {
                    push_set(&mut self.out, &complement(&[(0x0A, 0x0A)]));
                }
                Ok(plain)
            }
            '^' | '$' => {
                self.out.push(c);
                Ok(assertion)
            }
            '\\' => match self.escape(false)? {
                Some(member) => {
                    self.push_member(member);
                    Ok(plain)
                }
                None => Ok(assertion),
            },
            '*' | '+' | '?' | '{' => invalid(format!("{c} has nothing to repeat")),
            ')' | ']' | '}' | '|' => invalid(format!("{c} is written \\{c}")),
            c => {
                self.push_member(Member::Char(u32::from(c)));
                Ok(plain)
            }
        }
    }

    fn push_member(&mut self, member: Member) {
        let set = match member {
            Member::Char(c) => vec![(c, c)],
            Member::Set(set) => set,
        };
        let set = if self.flags.i { fold(set) } else { set };
        if let [(lo, hi)] = set[..]
            && lo == hi
        {
            push_char(&mut self.out, lo);
        } else {
            push_set(&mut self.out, &set);
        }
    }

    /// An escape after `\`. Outside a class, `\b` and `\B` are written to
    /// the output and give `None`.
    fn escape(&mut self, in_class: bool) -> Result<Option<Member>, PatternError> {
        let Some(c) = self.next() else {
            return invalid("the pattern ends with \\");
        };
        let member = match c {
            'n' => Member::Char(0x0A),
            'r' => Member::Char(0x0D),
            't' => Member::Char(0x09),
            'f' => Member::Char(0x0C),
            'v' => Member::Char(0x0B),
            'x' => Member::Char(self.hex()?),
            'd' => Member::Set(DIGITS.to_vec()),
            'D' => Member::Set(complement(DIGITS)),
            'w' => Member::Set(WORD.to_vec()),
            'W' => Member::Set(complement(WORD)),
            's' => Member::Set(SPACE.to_vec()),
            'S' => Member::Set(complement(SPACE)),
            'b' | 'B' if !in_class => {
                self.out.push('\\');
                self.out.push(c);
                return Ok(None);
            }
            c if c.is_ascii_punctuation() => Member::Char(u32::from(c)),
            c => return invalid(format!("\\{c} is not an escape of the subset")),
        };
        Ok(Some(member))
    }

    /// `HH` or `{H…}` after `\x`: a code point that is a character.
    fn hex(&mut self) -> Result<u32, PatternError> {
        let braces = self.peek() == Some('{');
        let (start, end) = if braces {
            let start = self.at + 1;
            let Some(len) = self.chars[start..].iter().position(|&c| c == '}') else {
                return invalid("\\x{ is not closed");
            };
            if !(1..=6).contains(&len) {
                return invalid("\\x{…} has 1 to 6 digits");
            }
            (start, start + len)
        } else {
            (self.at, self.at + 2)
        };
        let digits: String = self
            .chars
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .collect();
        if digits.len() != end - start || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
            return invalid("\\x takes two hexadecimal digits, or 1 to 6 in braces");
        }
        let code = u32::from_str_radix(&digits, 16).expect("hexadecimal digits");
        if char::from_u32(code).is_none() {
            return invalid(format!("\\x{{{digits}}} is not a character"));
        }
        self.at = end + usize::from(braces);
        Ok(code)
    }

    /// A class after `[`.
    fn class(&mut self) -> Result<(), PatternError> {
        let negated = self.peek() == Some('^');
        self.at += usize::from(negated);
        let mut set = Vec::new();
        let mut first = true;
        loop {
            let Some(c) = self.next() else {
                return invalid("a class is not closed");
            };
            let member = match c {
                ']' if !first => break,
                ']' | '[' | '^' => return invalid(format!("{c} in a class is written \\{c}")),
                '-' if !first && self.peek() != Some(']') => {
                    return invalid("- in a class is written \\- unless it comes first or last");
                }
                '\\' => self.escape(true)?.expect("no assertion in a class"),
                c => Member::Char(u32::from(c)),
            };
            first = false;
            let range = self.peek() == Some('-') && self.peek_at(1).is_some_and(|c| c != ']');
            match member {
                Member::Char(lo) if range => {
                    self.at += 1;
                    let hi = match self.next() {
                        Some('\\') => self.escape(true)?.expect("no assertion in a class"),
                        Some(c @ ('[' | '^')) => {
                            return invalid(format!("{c} in a class is written \\{c}"));
                        }
                        Some(c) => Member::Char(u32::from(c)),
                        None => return invalid("a class is not closed"),
                    };
                    let Member::Char(hi) = hi else {
                        return invalid("the end of a range is one character");
                    };
                    if hi < lo {
                        return invalid("the ends of a range are not in ascending order");
                    }
                    set.push((lo, hi));
                }
                Member::Char(c) => set.push((c, c)),
                Member::Set(_) if range => {
                    return invalid("the start of a range is one character");
                }
                Member::Set(s) => set.extend(s),
            }
        }
        let mut set = normalize(set);
        if self.flags.i {
            set = fold(set);
        }
        if negated {
            set = complement(&set);
        }
        push_set(&mut self.out, &set);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The functions

fn text<'a>(v: &'a Value, function: &str) -> &'a str {
    v.as_str()
        .unwrap_or_else(|| panic!("{function} needs a string, got {:?}", v.kind()))
}

/// The pattern of a call, or `RCL4011` or `RCL4012` at `pos`, the name of
/// the function.
fn compile(pos: Pos, pattern: &Value, function: &str) -> Result<Pattern, EvalError> {
    let source = text(pattern, function);
    Pattern::new(source).map_err(|e| match e {
        PatternError::Invalid(why) => EvalError::new(
            Code::INVALID_COMPUTED_PATTERN,
            pos,
            format!("the pattern {source:?} is not valid: {why}"),
        ),
        PatternError::TooLarge(why) => EvalError::new(
            Code::LIMIT_EXCEEDED,
            pos,
            format!("the pattern {source:?} is too large: {why}"),
        ),
    })
}

/// Calls `each` for the matches of values.md, section 14.2: an empty match
/// where the previous match ended is skipped, and the search goes on behind
/// a match, or one character further after an empty one.
fn each_match<'h>(re: &Regex, text: &'h str, mut each: impl FnMut(&Captures<'h>)) {
    let mut at = 0;
    let mut previous_end = None;
    while at <= text.len() {
        let Some(caps) = re.captures_at(text, at) else {
            break;
        };
        let m = caps.get(0).expect("group 0 takes part in every match");
        let empty = m.is_empty();
        if !(empty && previous_end == Some(m.start())) {
            each(&caps);
            previous_end = Some(m.end());
        }
        at = if empty {
            m.end() + text[m.end()..].chars().next().map_or(1, char::len_utf8)
        } else {
            m.end()
        };
    }
}

/// The matched text, then the text of every group; a group that took no
/// part in the match has the empty text.
fn groups(caps: &Captures<'_>) -> Value {
    Value::list(
        caps.iter()
            .map(|g| Value::str(g.map_or("", |m| m.as_str())))
            .collect(),
    )
}

/// `regex.matches(text, pattern)`.
pub fn matches(pos: Pos, s: &Value, pattern: &Value) -> Result<Value, EvalError> {
    let p = compile(pos, pattern, "regex.matches")?;
    Ok(Value::bool(p.re.is_match(text(s, "regex.matches"))))
}

/// `regex.find(text, pattern)`: the first match and its groups, or Missing.
pub fn find(pos: Pos, s: &Value, pattern: &Value) -> Result<Value, EvalError> {
    let p = compile(pos, pattern, "regex.find")?;
    Ok(p.re
        .captures(text(s, "regex.find"))
        .map_or(Value::MISSING, |caps| groups(&caps)))
}

/// `regex.findAll(text, pattern)`: every match in the form of `regex.find`.
pub fn find_all(pos: Pos, s: &Value, pattern: &Value) -> Result<Value, EvalError> {
    let p = compile(pos, pattern, "regex.findAll")?;
    let mut all = Vec::new();
    each_match(&p.re, text(s, "regex.findAll"), |caps| {
        all.push(groups(caps))
    });
    Ok(Value::list(all))
}

/// A part of a replacement.
enum Part<'a> {
    Text(&'a str),
    Group(usize),
}

/// The parts of a replacement: `$0` to `$9`, `${n}` and `$$`. Any other `$`,
/// and a group that the pattern does not have, are `RCL4005`. The
/// replacement is checked whole, before the search.
fn expansion(pos: Pos, replacement: &str, groups: usize) -> Result<Vec<Part<'_>>, EvalError> {
    let fail = |why: String| {
        Err(EvalError::new(
            Code::INVALID_ARGUMENT,
            pos,
            format!("the replacement {replacement:?} {why}"),
        ))
    };
    let mut parts = Vec::new();
    let mut rest = replacement;
    while let Some(i) = rest.find('$') {
        if i > 0 {
            parts.push(Part::Text(&rest[..i]));
        }
        let after = &rest[i + 1..];
        let (number, len) = match after.as_bytes().first() {
            Some(b'$') => {
                parts.push(Part::Text("$"));
                rest = &after[1..];
                continue;
            }
            Some(d @ b'0'..=b'9') => (Some(usize::from(d - b'0')), 1),
            Some(b'{') => match after.find('}') {
                Some(end) if end > 1 && after.as_bytes()[1..end].iter().all(u8::is_ascii_digit) => {
                    (after[1..end].parse::<usize>().ok(), end + 1)
                }
                _ => return fail("has ${ without a number and }".to_owned()),
            },
            _ => return fail("has a $ that is not $0 to $9, ${n} or $$".to_owned()),
        };
        match number {
            Some(n) if n <= groups => parts.push(Part::Group(n)),
            _ => {
                return fail(format!(
                    "names group {}, and the pattern has {groups}",
                    &after[..len]
                ));
            }
        }
        rest = &after[len..];
    }
    if !rest.is_empty() {
        parts.push(Part::Text(rest));
    }
    Ok(parts)
}

/// `regex.replace(text, pattern, replacement)`.
pub fn replace(
    pos: Pos,
    s: &Value,
    pattern: &Value,
    replacement: &Value,
) -> Result<Value, EvalError> {
    let p = compile(pos, pattern, "regex.replace")?;
    let parts = expansion(pos, text(replacement, "regex.replace"), p.groups)?;
    let t = text(s, "regex.replace");
    let mut out = String::with_capacity(t.len());
    let mut last = 0;
    each_match(&p.re, t, |caps| {
        let m = caps.get(0).expect("group 0 takes part in every match");
        out.push_str(&t[last..m.start()]);
        for part in &parts {
            match part {
                Part::Text(s) => out.push_str(s),
                Part::Group(n) => out.push_str(caps.get(*n).map_or("", |g| g.as_str())),
            }
        }
        last = m.end();
    });
    out.push_str(&t[last..]);
    Ok(Value::string(out))
}

/// `regex.split(text, pattern)`: the parts between the matches that are
/// not empty.
pub fn split(pos: Pos, s: &Value, pattern: &Value) -> Result<Value, EvalError> {
    let p = compile(pos, pattern, "regex.split")?;
    let t = text(s, "regex.split");
    let mut parts = Vec::new();
    let mut last = 0;
    each_match(&p.re, t, |caps| {
        let m = caps.get(0).expect("group 0 takes part in every match");
        if !m.is_empty() {
            parts.push(Value::str(&t[last..m.start()]));
            last = m.end();
        }
    });
    parts.push(Value::str(&t[last..]));
    Ok(Value::list(parts))
}

/// `regex.escape(text)`: `\` before each of `\ . + * ? ( ) [ ] { } | ^ $`.
pub fn escape(s: &Value) -> Value {
    let t = text(s, "regex.escape");
    let mut out = String::with_capacity(t.len());
    for c in t.chars() {
        if r"\.+*?()[]{}|^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    Value::string(out)
}
