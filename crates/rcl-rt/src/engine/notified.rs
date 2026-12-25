//! The handlers that count as notified when their scope starts: the option
//! `--run-handlers` (tool.md, section "Handlers that did not run").

use std::sync::Arc;

use super::{Body, Handler, Program, Sequence, Step};
use crate::diag::Pos;

/// What the option `--run-handlers` gives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Wanted {
    /// The option is not given.
    #[default]
    Nothing,
    /// `all`.
    All,
    /// Names of handlers and positions, as a person wrote them.
    Listed(Vec<String>),
}

/// The handlers of a program that count as notified.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Notified {
    /// No handler: a step has to notify it.
    #[default]
    Nothing,
    /// Every handler.
    All,
    /// The handlers whose names stand at these positions.
    These(Vec<Pos>),
}

impl Notified {
    /// Whether the handler counts as notified when its scope starts.
    pub fn has(&self, handler: &Handler) -> bool {
        match self {
            Notified::Nothing => false,
            Notified::All => true,
            Notified::These(positions) => positions.contains(&handler.pos),
        }
    }
}

/// Finds the handlers of `program` that the option names. The error is a text
/// for the person who gave the option: an entry that names no handler.
pub fn find(program: &Program, wanted: &Wanted) -> Result<Notified, String> {
    let listed = match wanted {
        Wanted::Nothing => return Ok(Notified::Nothing),
        Wanted::All => return Ok(Notified::All),
        Wanted::Listed(listed) => listed,
    };
    let mut handlers = Vec::new();
    collect(&program.scenario.seq, &mut Vec::new(), &mut handlers);
    let mut found = Vec::new();
    for entry in listed {
        let before = found.len();
        // A name holds no colon, and a position always does.
        found.extend(handlers.iter().filter_map(|handler| {
            let named = handler.name == *entry
                || program
                    .position(handler.pos)
                    .is_some_and(|at| at.to_string() == *entry);
            named.then_some(handler.pos)
        }));
        if found.len() == before {
            let what = match entry.contains(':') {
                true => "the position",
                false => "the handler",
            };
            return Err(format!(
                "the option --run-handlers names {what} {entry:?}, and the program has no such \
                 handler"
            ));
        }
    }
    Ok(Notified::These(found))
}

/// Adds the handlers of `seq` and of every sequence inside it. A module that
/// several steps invoke is one, so its handlers are added once.
fn collect<'p>(seq: &'p Sequence, seen: &mut Vec<*const Sequence>, out: &mut Vec<&'p Handler>) {
    for handler in &seq.handlers {
        out.push(handler);
        collect(&handler.seq, seen, out);
    }
    for step in &seq.steps {
        match step {
            Step::Value { .. } | Step::Session(_) => {}
            Step::Invoke(inv) => {
                match &inv.body {
                    Body::Op(_) => {}
                    Body::Group(inner) => collect(inner, seen, out),
                    Body::Module(module) => {
                        let of = Arc::as_ptr(&module.seq);
                        if !seen.contains(&of) {
                            seen.push(of);
                            collect(&module.seq, seen, out);
                        }
                    }
                }
                for hook in [&inv.on_failure, &inv.always].into_iter().flatten() {
                    collect(hook, seen, out);
                }
            }
            Step::Match(m) => {
                for inner in m.cases.iter().map(|(_, seq)| seq).chain(&m.otherwise) {
                    collect(inner, seen, out);
                }
            }
        }
    }
}
