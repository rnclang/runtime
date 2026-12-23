//! Tags: the steps of a run that `--tags` and `--skip-tags` select
//! (execution.md, section 11; design/runtime.md, section 13.25).
//!
//! [`select`] makes the program of such a run before the run starts: a copy
//! of the program without the steps that are left out. The engine runs the
//! copy and knows nothing about tags. A run without a selection makes no
//! copy.
//!
//! One walk over the program does all of it. It goes through the steps in
//! their order and down into their sequences, with the `State` that the
//! tags around a sequence give it. A module that several invocations reach
//! is walked and copied once for each state. For every step the walk keeps
//! what a read of its result finds (`End`), so a read of a later step
//! needs no search: a name is bound before it is read.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use super::{
    Binding, Body, Expr, Level, Match, Module, Program, Scenario, Sequence, SessionAddr, Step,
};
use crate::diag::Pos;
use crate::message::{Shown, public};
use crate::say;
use crate::value::Value;

/// The tag of a step that every `--tags` selects.
const ALWAYS: &str = "always";

/// The tag of a list that is a gate: it is open only if `--tags` names a tag
/// of the list.
const NEVER: &str = "never";

/// What a program knows about the tags of a sequence: the table `rcl_sel`.
#[derive(Default)]
pub struct Sel {
    /// One row for each step of the sequence, in their order.
    pub steps: Vec<SelStep>,
    /// The symbols of `@unit.tags` of the file, for the sequence of a
    /// scenario.
    pub unit_tags: Vec<usize>,
    /// What the output of the sequence reads.
    pub output_reads: Vec<Read>,
    /// The tags of the program, for the sequence of its entry scenario.
    pub program: Option<ProgramTags>,
}

/// The tags of a step and what its functions read: the table
/// `rcl_sel_step`.
#[derive(Debug, Default)]
pub struct SelStep {
    /// The symbols of `@tags` before the step, as indexes into the tags of
    /// the program.
    pub tags: Vec<usize>,
    /// The names of steps and of `values` that its functions read.
    pub reads: Vec<Read>,
}

/// A name that a function reads: the table `rcl_read`, resolved when the
/// program is loaded.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Read {
    /// The number of sequences outward from the place to the sequence of the
    /// row that binds the name.
    pub outward: usize,
    /// The index of the row in that sequence.
    pub index: usize,
    /// The position of the name.
    pub pos: Pos,
    /// Whether the expression reads the output of the result.
    pub output: bool,
}

/// The pass that makes the program of a run, [`pass`], as a value: only a
/// program with tags holds its code.
pub type Pass = fn(&Program, &TagOptions, bool) -> Result<Selected, String>;

/// The tags of a program.
pub struct ProgramTags {
    /// The names, each once, in ascending order of their bytes.
    pub names: Vec<String>,
    /// The module where the selection starts, for a program that a tool
    /// writes around an entry scenario (inventory.md, section 7.4). `None`:
    /// the selection starts at the program.
    pub start: Option<Arc<Module>>,
    /// The pass.
    pub pass: Pass,
}

/// What the options `--tags` and `--skip-tags` give: each tag once, in
/// ascending order of the bytes of the names. Empty without the option.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TagOptions {
    /// `--tags`.
    pub tags: Vec<String>,
    /// `--skip-tags`.
    pub skip_tags: Vec<String>,
}

impl TagOptions {
    /// Whether the command line has one of the two options.
    fn given(&self) -> bool {
        !self.tags.is_empty() || !self.skip_tags.is_empty()
    }
}

/// The program of a run with a selection.
pub struct Selected {
    /// The program without the steps that the run leaves out.
    pub program: Program,
    /// The steps that the run leaves out, for a report. A step inside one of
    /// them is not listed. A module has its steps here once for each state
    /// that reaches it.
    pub left_out: Vec<LeftOut>,
    /// The warning of a run that writes no output, because the output of the
    /// entry scenario reads a step that is left out.
    pub warning: Option<Shown>,
}

/// A step that a run leaves out.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LeftOut {
    /// The position of the head of the step.
    pub pos: Pos,
    /// The tags of the directive before the step. Those that it inherits
    /// depend on the way to it.
    pub tags: Vec<String>,
    /// Why the run leaves it out.
    pub why: Why,
}

/// Why a run leaves a step out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    /// It has a tag of `--skip-tags`.
    Skipped,
    /// A list with `never` stands before it or around it, and `--tags` names
    /// no tag of that list.
    OnRequest,
    /// It has no tag of `--tags`.
    NotNamed,
    /// It holds no operation of the run.
    Empty,
}

impl Why {
    /// The reason in words, after the position of the step.
    fn text(self) -> &'static str {
        match self {
            Why::Skipped => "it has a tag of --skip-tags",
            Why::OnRequest => "it has the tag never, and --tags does not ask for it",
            Why::NotNamed => "it has no tag of --tags",
            Why::Empty => "it holds no operation of the run",
        }
    }
}

/// What the tags around a sequence say about its steps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Before the selection starts: the steps of a program that a tool wrote
    /// around the entry scenario. All of them are performed.
    Outside,
    /// A hook, a handler, or an operation that is a module. All of its steps
    /// are performed.
    Whole,
    /// No step is selected.
    Barred(Why),
    /// A step is selected if its own tags say so.
    Unwanted,
    /// A step is selected unless its own tags bar it.
    Wanted,
}

impl State {
    /// Whether every step is performed.
    fn all(self) -> bool {
        matches!(self, State::Outside | State::Whole)
    }

    /// Why a step in this state is left out.
    fn why(self) -> Why {
        match self {
            State::Barred(why) => why,
            State::Unwanted => Why::NotNamed,
            State::Outside | State::Whole | State::Wanted => Why::Empty,
        }
    }
}

/// What a read of a step or of a `value` row finds. The position is that of
/// the step that the run leaves out.
#[derive(Clone, Copy)]
enum End {
    /// A result with its output, or a value.
    Bound,
    /// A result whose output reads a step that is left out.
    NoOutput(Pos),
    /// Nothing: the step is left out, or the value reads such a step.
    Nothing(Pos),
}

/// A sequence on the way of the walk.
struct Place<'a> {
    seq: &'a Sequence,
    state: State,
    /// The place around it, up to the sequence of a scenario.
    parent: Option<&'a Place<'a>>,
    /// One entry for each step that the walk has passed.
    ends: RefCell<Vec<End>>,
    /// For each session row: the reads of its settings that end at a step
    /// that is left out, each with the position of that step.
    settings: RefCell<Vec<Vec<(Pos, Pos)>>>,
    /// The handlers that a step of the run can notify.
    notified: RefCell<Vec<usize>>,
    /// The step that is left out and that the output reads.
    output: Cell<Option<Pos>>,
}

impl<'a> Place<'a> {
    fn new(seq: &'a Sequence, state: State, parent: Option<&'a Place<'a>>) -> Place<'a> {
        Place {
            seq,
            state,
            parent,
            ends: RefCell::default(),
            settings: RefCell::new(vec![Vec::new(); seq.sessions.len()]),
            notified: RefCell::default(),
            output: Cell::new(None),
        }
    }

    fn up(&self, outward: usize) -> &Place<'a> {
        let mut place = self;
        for _ in 0..outward {
            place = place.parent.expect("a row names a sequence around it");
        }
        place
    }

    /// The reads that end at a step that is left out, each with the position
    /// of that step.
    fn broken(&self, reads: &[Read]) -> Vec<(Pos, Pos)> {
        reads
            .iter()
            .filter_map(|read| {
                let ends = self.up(read.outward).ends.borrow();
                match ends.get(read.index) {
                    Some(End::Nothing(step)) => Some((read.pos, *step)),
                    Some(End::NoOutput(step)) if read.output => Some((read.pos, *step)),
                    _ => None,
                }
            })
            .collect()
    }
}

/// The copy of a sequence.
struct Copy {
    seq: Sequence,
    /// Whether the run performs or enters one of its steps.
    entered: bool,
    /// [`Place::output`].
    output: Option<Pos>,
}

/// The copy of a module for one state.
#[derive(Clone)]
struct Known {
    of: *const Module,
    state: State,
    module: Arc<Module>,
    entered: bool,
    output: Option<Pos>,
}

/// The walk.
struct Walk<'a> {
    program: &'a Program,
    names: &'a [String],
    start: Option<&'a Arc<Module>>,
    options: &'a TagOptions,
    run_handlers: bool,
    modules: Vec<Known>,
    /// Whether an operation is selected.
    selected: bool,
    left_out: Vec<LeftOut>,
    /// The first read of a step of the run that ends at a step that is left
    /// out, and that step.
    refused: Option<(Pos, Pos)>,
}

/// Makes the program of a run with the options `options`: without the steps
/// that the run leaves out. `None` if the run performs every step.
/// `run_handlers` is the option `--run-handlers`.
///
/// The error is a text for the person who gave the options: a tag that the
/// program does not have, a selection without an operation, or `RCL2012`, a
/// step of the run that reads a step that the run leaves out (execution.md,
/// section 11.6).
pub fn select(
    program: &Program,
    options: &TagOptions,
    run_handlers: bool,
) -> Result<Option<Selected>, String> {
    match program_tags(program) {
        Some(tags) if options.given() || tags.names.iter().any(|name| name == NEVER) => {
            (tags.pass)(program, options, run_handlers).map(Some)
        }
        None if options.given() => {
            let (option, tag) = match options.tags.first() {
                Some(tag) => ("tags", tag),
                None => ("skip-tags", &options.skip_tags[0]),
            };
            Err(unknown(option, tag, "no tags"))
        }
        _ => Ok(None),
    }
}

/// The error of an option with a tag that the program does not have.
fn unknown(option: &str, tag: &str, known: &str) -> String {
    format!("the option --{option} names the tag {tag}, and the program has {known}")
}

/// Makes the program of a run for [`select`].
pub fn pass(
    program: &Program,
    options: &TagOptions,
    run_handlers: bool,
) -> Result<Selected, String> {
    let scenario = &program.scenario;
    let tags = program_tags(program);
    let names = tags.map_or(&[][..], |t| &t.names);
    for (option, given) in [("tags", &options.tags), ("skip-tags", &options.skip_tags)] {
        if let Some(tag) = given.iter().find(|tag| !names.contains(tag)) {
            let known = format!("the tags {}", names.join(", "));
            return Err(unknown(option, tag, &known));
        }
    }
    let mut walk = Walk {
        program,
        names,
        start: tags.and_then(|t| t.start.as_ref()),
        options,
        run_handlers,
        modules: Vec::new(),
        selected: false,
        left_out: Vec::new(),
        refused: None,
    };
    let state = match walk.start {
        Some(_) => State::Outside,
        None => walk.first(&scenario.seq),
    };
    let copy = walk.sequence(&Place::new(&scenario.seq, state, None));
    if options.given() && !walk.selected {
        return Err("--tags and --skip-tags select no operation".to_owned());
    }
    if let Some((read, step)) = walk.refused {
        let text = |pos| program.position(pos).map(ToString::to_string);
        let why = walk.left_out.iter().find(|l| l.pos == step);
        return Err(format!(
            "{}: RCL2012: the run reads the result of the step at {}, which it leaves out: {}",
            text(read).unwrap_or_default(),
            text(step).unwrap_or_default(),
            why.map_or("", |l| l.why.text())
        ));
    }
    Ok(Selected {
        program: Program {
            positions: program.positions.clone(),
            scenario: Scenario {
                params: scenario.params.clone(),
                seq: copy.seq,
            },
        },
        left_out: walk.left_out,
        warning: copy.output.and_then(|step| {
            let message = say!(
                "the run writes no output: the output reads the result of the step at {}, \
                 which the run leaves out",
                public(program.position(step)?)
            );
            Some(message.shown(Level::Public))
        }),
    })
}

/// The tags of a program, or `None` for a program without tags.
pub fn program_tags(program: &Program) -> Option<&ProgramTags> {
    program.scenario.seq.sel.as_ref()?.program.as_ref()
}

impl Walk<'_> {
    /// The state of what stands below the tags `list` in a sequence of the
    /// state `state`.
    fn below(&self, state: State, list: &[usize]) -> State {
        if state.all() || state == State::Barred(Why::Skipped) {
            return state;
        }
        let holds = |name: &str| list.iter().any(|&tag| self.names[tag] == name);
        let any = |given: &[String]| given.iter().any(|name| holds(name));
        let asked = any(&self.options.tags);
        if any(&self.options.skip_tags) {
            State::Barred(Why::Skipped)
        } else if matches!(state, State::Barred(_)) {
            state
        } else if holds(NEVER) && !asked {
            State::Barred(Why::OnRequest)
        } else if asked || holds(ALWAYS) {
            State::Wanted
        } else {
            state
        }
    }

    /// The state of the sequence of the scenario where the selection starts.
    fn first(&self, seq: &Sequence) -> State {
        let state = match self.options.tags.is_empty() {
            true => State::Wanted,
            false => State::Unwanted,
        };
        self.scenario(state, seq)
    }

    /// The state of the sequence of a scenario, below the tags of its file.
    fn scenario(&self, state: State, seq: &Sequence) -> State {
        match &seq.sel {
            Some(sel) => self.below(state, &sel.unit_tags),
            None => state,
        }
    }

    /// The position of `pos` in an order of all files.
    fn order(&self, pos: Pos) -> Option<(&str, u32, u32)> {
        let at = self.program.position(pos)?;
        Some((&at.file, at.line, at.column))
    }

    /// Notes reads of the run that end at a step that is left out. The one
    /// with the first position is reported.
    fn refuse(&mut self, broken: &[(Pos, Pos)]) {
        for &(read, step) in broken {
            if self
                .refused
                .is_none_or(|(first, _)| self.order(read) < self.order(first))
            {
                self.refused = Some((read, step));
            }
        }
    }

    /// A step of the run uses the session `addr`: the settings of the
    /// session, and of those that it works through, are read.
    fn uses(&mut self, place: &Place<'_>, addr: SessionAddr) {
        let SessionAddr::Row { outward, index } = addr else {
            return;
        };
        let place = place.up(outward);
        self.refuse(&place.settings.borrow()[index]);
        if let Some(via) = place.seq.sessions[index].via {
            self.uses(place, via);
        }
    }

    /// The copy of a sequence at `place`.
    fn sequence(&mut self, place: &Place<'_>) -> Copy {
        let seq = place.seq;
        let none = SelStep::default();
        let rows = seq.sel.as_ref().map_or(&[][..], |sel| &sel.steps);
        let mut steps = Vec::with_capacity(seq.steps.len());
        let mut entered = place.state.all();
        for (index, step) in seq.steps.iter().enumerate() {
            let row = rows.get(index).unwrap_or(&none);
            let broken = place.broken(&row.reads);
            let state = self.below(place.state, &row.tags);
            let listed = self.left_out.len();
            let (step, pos, end) = match step {
                Step::Value { slot, expr } => {
                    let (expr, end) = match broken.first() {
                        // The row stays: it still separates two batches of a
                        // group with `concurrency`.
                        Some(&(_, step)) => {
                            let missing = Expr::new(expr.pos, |_, _| Ok(Value::MISSING));
                            (missing, End::Nothing(step))
                        }
                        None => (expr.clone(), End::Bound),
                    };
                    steps.push(Step::Value { slot: *slot, expr });
                    place.ends.borrow_mut().push(end);
                    continue;
                }
                Step::Session(binding) => {
                    let args = match broken.is_empty() {
                        true => binding.args.clone(),
                        false => Vec::new(),
                    };
                    steps.push(Step::Session(Binding { args, ..*binding }));
                    place.settings.borrow_mut()[binding.row] = broken;
                    place.ends.borrow_mut().push(End::Bound);
                    continue;
                }
                Step::Match(m) => {
                    let (m, end) = self.cases(m, place, state);
                    (Step::Match(m), step_pos(step), end)
                }
                Step::Invoke(inv) => {
                    let mut inv = inv.clone();
                    let end = self.body(&mut inv.body, inv.on, place, state);
                    if end.is_some() {
                        for hook in [&mut inv.on_failure, &mut inv.always] {
                            *hook = hook
                                .as_ref()
                                .map(|seq| Arc::new(self.inside(seq, State::Whole, place).seq));
                        }
                        for addr in inv.target.iter().chain(&inv.on).chain(&inv.using) {
                            self.uses(place, *addr);
                        }
                        for n in &inv.notify {
                            place.up(n.outward).notify(n.index);
                        }
                    }
                    (Step::Invoke(inv), step_pos(step), end)
                }
            };
            let end = match end {
                Some(end) => {
                    entered = true;
                    self.refuse(&broken);
                    steps.push(step);
                    end
                }
                None => {
                    // The steps inside it are left out with it.
                    self.left_out.truncate(listed);
                    self.left_out.push(LeftOut {
                        pos,
                        tags: row.tags.iter().map(|&t| self.names[t].clone()).collect(),
                        why: state.why(),
                    });
                    End::Nothing(pos)
                }
            };
            place.ends.borrow_mut().push(end);
        }
        let mut handlers = seq.handlers.clone();
        if entered {
            if self.run_handlers {
                (0..handlers.len()).for_each(|index| place.notify(index));
            }
            // A handler that runs can notify another one.
            let mut next = 0;
            loop {
                let notified = place.notified.borrow().get(next).copied();
                let Some(index) = notified else { break };
                next += 1;
                let handler = &seq.handlers[index];
                handlers[index].seq = Arc::new(self.inside(&handler.seq, State::Whole, place).seq);
            }
        }
        let reads = seq.sel.as_ref().map_or(&[][..], |sel| &sel.output_reads);
        let output = place.broken(reads).first().map(|&(_, step)| step);
        place.output.set(output);
        Copy {
            seq: Sequence {
                slots: seq.slots,
                steps,
                handlers,
                output: seq.output.clone().filter(|_| output.is_none()),
                sessions: seq.sessions.clone(),
                sel: None,
            },
            entered,
            output,
        }
    }

    /// The copy of a sequence that a step at `place` holds.
    fn inside(&mut self, seq: &Sequence, state: State, place: &Place<'_>) -> Copy {
        self.sequence(&Place::new(seq, state, Some(place)))
    }

    /// Puts the copy of its sequence into the body of an invocation or of a
    /// group with the session `on`. Gives what a read of the step finds, or
    /// `None` if the run leaves the step out.
    fn body(
        &mut self,
        body: &mut Body,
        on: Option<SessionAddr>,
        place: &Place<'_>,
        state: State,
    ) -> Option<End> {
        let (entered, output) = match body {
            Body::Group(seq) => {
                let inner = Place::new(seq, state, Some(place));
                let copy = self.sequence(&inner);
                if let Some(SessionAddr::Own(index)) = on
                    && copy.entered
                {
                    self.uses(&inner, SessionAddr::Row { outward: 0, index });
                }
                *seq = Arc::new(copy.seq);
                (copy.entered, copy.output)
            }
            Body::Module(module) if !module.operation => {
                let known = self.module(module, state);
                *module = known.module;
                (known.entered, known.output)
            }
            Body::Module(_) | Body::Op(_) => {
                self.selected |= state == State::Wanted;
                (state == State::Wanted, None)
            }
        };
        (entered || state.all()).then(|| output.map_or(End::Bound, End::NoOutput))
    }

    /// The copy of a module that is no operation, for an invocation in the
    /// state `state`.
    fn module(&mut self, module: &Arc<Module>, state: State) -> Known {
        let state = match state {
            State::Outside if self.start.is_some_and(|m| Arc::ptr_eq(m, module)) => {
                self.first(&module.seq)
            }
            state => self.scenario(state, &module.seq),
        };
        let of = Arc::as_ptr(module);
        if let Some(known) = self.modules.iter().find(|k| k.of == of && k.state == state) {
            return known.clone();
        }
        let mut known = Known {
            of,
            state,
            module: Arc::clone(module),
            entered: true,
            output: None,
        };
        // A module sees no name of its caller, so nothing in one that is
        // performed as a whole can read a step that is left out.
        if state != State::Whole {
            let copy = self.sequence(&Place::new(&module.seq, state, None));
            known.entered = copy.entered;
            known.output = copy.output;
            known.module = Arc::new(Module {
                seq: Arc::new(copy.seq),
                ..Module::clone(module)
            });
        }
        self.modules.push(known.clone());
        known
    }

    /// The copy of a `match` step, and what a read of its result finds, or
    /// `None` if the run leaves it out.
    fn cases(&mut self, m: &Match, place: &Place<'_>, state: State) -> (Match, Option<End>) {
        let mut m = m.clone();
        let mut entered = state.all();
        let mut output = None;
        for seq in m
            .cases
            .iter_mut()
            .map(|(_, seq)| seq)
            .chain(&mut m.otherwise)
        {
            let copy = self.inside(seq, state, place);
            *seq = Arc::new(copy.seq);
            entered |= copy.entered;
            output = output.or(copy.output);
        }
        let end = output.map_or(End::Bound, End::NoOutput);
        (m, entered.then_some(end))
    }
}

impl Place<'_> {
    /// Adds a handler of the sequence to those that can run, unless it is
    /// there.
    fn notify(&self, index: usize) {
        let mut notified = self.notified.borrow_mut();
        if !notified.contains(&index) {
            notified.push(index);
        }
    }
}

/// The position of the head of a step.
fn step_pos(step: &Step) -> Pos {
    match step {
        Step::Value { expr, .. } => expr.pos,
        Step::Session(binding) => binding.pos,
        Step::Invoke(inv) => inv.pos,
        Step::Match(m) => m.pos,
    }
}
