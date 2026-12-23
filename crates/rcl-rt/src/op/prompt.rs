//! `prompt` and `prompt.secret`: ask a person a question on the terminal of
//! the program (operations.md, section 5.1).
//!
//! The terminal is a service of the run ([`crate::terminal`]): the
//! controlling terminal of the program, a pseudo terminal in a test, or
//! none. A prompt takes it for all of its questions, so the questions of
//! steps that run at the same time do not mix. Without a terminal the
//! output is `default`; without `default` the operation fails with
//! `RCL5009` before it starts. A dry run asks as a run does.

use crate::diag::Code;
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{Failure, Progress};
use crate::message::Quote;
use crate::op::contract::{self, prompt, prompt_secret};
use crate::say;
use crate::terminal::Dialog;
use crate::value::Value;

/// The operation `prompt`, or `prompt.secret`.
#[derive(Debug)]
pub struct Prompt {
    /// What is typed is not shown: `prompt.secret`.
    secret: bool,
}

/// The operation `prompt`.
pub static PROMPT: Prompt = Prompt { secret: false };

/// The operation `prompt.secret`.
pub static PROMPT_SECRET: Prompt = Prompt { secret: true };

/// What one prompt asks.
struct Question<'a> {
    text: String,
    default: Option<&'a str>,
    hidden: bool,
    allow_empty: bool,
    confirm: bool,
}

impl Operation for Prompt {
    fn info(&self) -> &'static OpInfo {
        if self.secret {
            &contract::PROMPT_SECRET
        } else {
            &contract::PROMPT
        }
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let text = args.get(prompt::TEXT).as_str().unwrap_or_default();
        let default = args.get(prompt::DEFAULT).as_str();
        let question = Question {
            // The default of `prompt.secret` is not shown.
            text: match default {
                Some(d) if !self.secret => format!("{text} [{d}]"),
                _ => text.to_owned(),
            },
            default,
            hidden: self.secret,
            allow_empty: !self.secret && args.get(prompt::ALLOW_EMPTY).as_bool() == Some(true),
            confirm: self.secret && args.get(prompt_secret::CONFIRM).as_bool() == Some(true),
        };
        let watch = cx.watch();
        let answer = cx
            .terminal
            .take(&watch)
            .and_then(|mut dialog| converse(&mut *dialog, &question, &watch));
        match answer {
            Ok(Some(line)) => Outcome::output(Value::string(line)),
            Ok(None) if default.is_some() => Outcome::output(args.get(prompt::DEFAULT).clone()),
            Ok(None) => Outcome::failure(
                Failure::new(
                    Code::NO_TERMINAL,
                    Progress::NotStarted,
                    say!(
                        "the program has no terminal to ask: {}",
                        Quote::new(text, args.public(prompt::TEXT))
                    ),
                ),
                Some(false),
            ),
            Err(f) => Outcome::failure(f, Some(false)),
        }
    }
}

/// Asks until the person gives an answer (rules 2 to 4). `None` if the
/// program has no terminal.
fn converse(
    dialog: &mut dyn Dialog,
    question: &Question<'_>,
    watch: &crate::clock::Watch<'_>,
) -> Result<Option<String>, Failure> {
    loop {
        let Some(first) = dialog.ask(&question.text, question.hidden, watch)? else {
            return Ok(None);
        };
        if first.0.is_empty() {
            if let Some(default) = question.default {
                return Ok(Some(default.to_owned()));
            }
            if question.allow_empty {
                return Ok(Some(String::new()));
            }
            continue;
        }
        if question.confirm {
            let again = format!("{} (again)", question.text);
            let Some(second) = dialog.ask(&again, question.hidden, watch)? else {
                return Ok(None);
            };
            if second.0 != first.0 {
                dialog.say("The two answers differ. Please give them again.")?;
                continue;
            }
        }
        return Ok(Some(String::from_utf8_lossy(&first.0).into_owned()));
    }
}
