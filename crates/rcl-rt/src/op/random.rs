//! `random.string`: makes a string of random characters, such as a
//! password (operations.md, section 5.2).
//!
//! Each character is chosen on its own from the source of randomness of
//! the system, with the same chance for every character of the alphabet.
//! Without `path` the operation uses no machine. With `path` the value is
//! kept in a file on the target: the machine call `create` reads a file
//! that has the path, or makes the file in one step through a new file and
//! a hard link, so that two runs agree on one value.

use crate::diag::Code;
use crate::engine::op::{ArgError, Diff};
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{CreateRequest, Created, Failure, Progress};
use crate::message::{Message, public};
use crate::op::contract::{self, random_string};
use crate::op::file::invalid;
use crate::op::fs::{check_path, check_range, failed};
use crate::say;
use crate::secure;
use crate::value::Value;

/// The operation `random.string`.
#[derive(Debug)]
pub struct RandomString;

/// The operation `random.string`.
pub static RANDOM_STRING: RandomString = RandomString;

/// The characters without `alphabet`: the letters and the digits of ASCII.
const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// The mode of a new file without `mode`.
const MODE: u32 = 0o600;

impl Operation for RandomString {
    fn info(&self) -> &'static OpInfo {
        &contract::RANDOM_STRING
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        let info = self.info();
        check_range(info, args, random_string::LENGTH, 1..=4096)?;
        if let Some(alphabet) = args.get(random_string::ALPHABET).as_str() {
            let mut seen: Vec<char> = alphabet.chars().collect();
            let count = seen.len();
            seen.sort_unstable();
            seen.dedup();
            if count == 0 || seen.len() != count {
                return Err(ArgError::new(
                    random_string::ALPHABET,
                    "alphabet of random.string must hold at least one character, and no character twice",
                ));
            }
        }
        check_path(info, args, random_string::PATH)?;
        check_range(info, args, random_string::MODE, 0..=0o7777)
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        if let Err(why) = combinations(args) {
            return invalid(why);
        }
        let value = match generate(args) {
            Ok(value) => value,
            Err(f) => return failed(f),
        };
        let Some(path) = args.get(random_string::PATH).as_str() else {
            return Outcome::output(Value::string(value));
        };
        let mut content = value.clone().into_bytes();
        content.push(b'\n');
        let text = |index: usize| args.get(index).as_str().map(str::to_owned);
        let request = CreateRequest {
            path: path.to_owned(),
            content,
            owner: text(random_string::OWNER),
            group: text(random_string::GROUP),
            mode: args
                .get(random_string::MODE)
                .as_int()
                .and_then(|m| u32::try_from(m).ok())
                .unwrap_or(MODE),
        };
        // The output is what the file holds after the call, also for a
        // new file: the scripted host reports the value that the harness
        // chose (conformance/README.md, "Cases of the run stage").
        match cx.machine.create(&request, &cx.watch()) {
            Ok(Created::New { content, warnings }) => match kept(path, content) {
                Ok(kept) => Outcome {
                    output: Value::string(kept),
                    warnings: warnings.into_iter().map(Message::from).collect(),
                    ..Outcome::success(Some(true), Vec::new())
                },
                Err(f) => failed(f.after_change(true)),
            },
            Ok(Created::Exists(content)) => match kept(path, content) {
                Ok(kept) => Outcome::output(Value::string(kept)),
                Err(f) => failed(f),
            },
            Err(f) => failed(f),
        }
    }

    /// A dry run reads a file that exists, and its output is the value. For
    /// a path where nothing is, it writes nothing, and the output is not
    /// known (operations.md, section 5.2).
    fn compare(&self, cx: &mut OpCx<'_>, args: &Args) -> (Outcome, Option<Diff>) {
        if let Err(why) = combinations(args) {
            return (invalid(why), None);
        }
        let Some(path) = args.get(random_string::PATH).as_str() else {
            return (Outcome::success(Some(false), Vec::new()), None);
        };
        let outcome = match cx.machine.existing(path, &cx.watch()) {
            Ok(None) => Outcome::success(Some(true), Vec::new()),
            Ok(Some(content)) => match kept(path, content) {
                Ok(kept) => Outcome::output(Value::string(kept)),
                Err(f) => failed(f),
            },
            Err(f) => failed(f),
        };
        (outcome, None)
    }
}

/// `owner`, `group` or `mode` without `path` fails at the operation,
/// before it starts.
fn combinations(args: &Args) -> Result<(), Message> {
    if !args.get(random_string::PATH).is_missing() {
        return Ok(());
    }
    let given: Vec<&str> = [
        random_string::OWNER,
        random_string::GROUP,
        random_string::MODE,
    ]
    .into_iter()
    .filter(|&i| !args.get(i).is_missing())
    .map(|i| contract::RANDOM_STRING.args[i])
    .collect();
    if given.is_empty() {
        return Ok(());
    }
    Err(say!(
        "random.string without path takes no {}",
        public(given.join(", "))
    ))
}

/// The value of a file that exists: its content without one line feed at
/// its end.
fn kept(path: &str, mut content: Vec<u8>) -> Result<String, Failure> {
    if content.last() == Some(&b'\n') {
        content.pop();
    }
    if content.is_empty() {
        return Err(Failure::new(
            Code::FILE_ERROR,
            Progress::Completed,
            say!(
                "{} holds no value: the file is empty or holds only a line feed",
                public(path)
            ),
        ));
    }
    String::from_utf8(content).map_err(|_| {
        Failure::new(
            Code::NOT_TEXT,
            Progress::Completed,
            say!("{} holds a value that is not valid UTF-8", public(path)),
        )
    })
}

/// Makes a value of `length` characters of the alphabet.
fn generate(args: &Args) -> Result<String, Failure> {
    let length = args
        .get(random_string::LENGTH)
        .as_int()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    let alphabet: Vec<char> = args
        .get(random_string::ALPHABET)
        .as_str()
        .unwrap_or(ALPHABET)
        .chars()
        .collect();
    choose(length, &alphabet, &mut |buf| secure::random(buf)).map_err(|e| {
        Failure::new(
            Code::OPERATION_FAILED,
            Progress::NotStarted,
            say!("the source of randomness of the system failed: {}", e),
        )
    })
}

/// Chooses `length` characters of `alphabet`, each with the same chance.
/// A random number of 32 bits that falls above the largest multiple of the
/// size of the alphabet is drawn again, so that no character is more
/// likely than another.
pub fn choose(
    length: usize,
    alphabet: &[char],
    source: &mut dyn FnMut(&mut [u8]) -> std::io::Result<()>,
) -> std::io::Result<String> {
    let size = u64::try_from(alphabet.len()).unwrap_or(u64::MAX).max(1);
    let zone = (1u64 << 32) / size * size;
    let mut out = String::with_capacity(length);
    let mut buf = [0u8; 256];
    let mut count = 0;
    while count < length {
        source(&mut buf)?;
        for word in buf.as_chunks::<4>().0 {
            let n = u64::from(u32::from_le_bytes(*word));
            if n >= zone {
                continue;
            }
            let index = usize::try_from(n % size).unwrap_or(0);
            out.push(alphabet[index]);
            count += 1;
            if count == length {
                break;
            }
        }
    }
    secure::wipe(&mut buf);
    Ok(out)
}
