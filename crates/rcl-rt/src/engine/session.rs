//! The sessions of a run (design/runtime.md, sections 13.17 to 13.20).
//!
//! A run of a sequence makes one [`Session`] for each row of its table: a
//! managed and an undeclared row get a new session, and a required row
//! gets the session that `using` of the invocation names. A step of the
//! kind `session` binds the settings of a managed row; an undeclared row
//! has the defaults of its type from the start.
//!
//! An operation needs its session before each try. [`Engine::ready`] makes
//! the session below ready first, then opens the session with up to three
//! tries through the provider of the run, and reports `opening` after each
//! try. Only `RCL5301` leads to a further try. A session that lost its
//! connection gets more tries, until its `reconnectTimeout` is over, and the
//! timeout of the operation stands still meanwhile. After each try that gave
//! a connection, it compares the kernel that the machine reports with the
//! kernel of the row: a difference gives the connection up without a
//! `closed` event and fails the opening with `RCL5307`. Operations on other
//! threads that need the same session wait for that one opening. A session of a
//! type with the profile `build` is the machine of the program: it is
//! always ready, reports nothing and is never closed.
//!
//! A connection is lost when it says so, or when a call failed with
//! `RCL5304`; a session that works through it is lost with it. A session of
//! the type `sudo` has no connection of its own, so its loss is that of the
//! session below. Nothing happens at that moment: the next operation that needs the session opens
//! it again. `reboot` ends the connections to its system and opens them
//! again itself, with one try at a time ([`super::restart`]). When the run
//! of a sequence ends, its sessions are closed in the reverse order of the
//! rows, and each one that was ready reports `closed`.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use super::control::Control;
use super::run::{Change, Engine, Scope};
use super::{Level, SessionAddr, SessionKind, SessionRow};
use crate::clock::{Clock, Waited, Watch};
use crate::diag::Code;
use crate::event::{Event, StepInfo};
use crate::host::{Failure, Machine, Progress};
use crate::message::{Message, public};
use crate::say;
use crate::session::{Below, Connection, Profile, SessionType, Settings};
use crate::value::Value;

/// The most tries of one opening (sessions.md, section 6.3).
pub(super) const TRIES: u32 = 3;

/// The waits before the second and the third try, in nanoseconds.
const WAITS: [i64; 2] = [1_000_000_000, 3_000_000_000];

/// The wait before every later try, after a connection was lost.
const LATER: i64 = 10_000_000_000;

/// How long an opening waits before the try `attempt`, whose number is above
/// 1, in nanoseconds.
pub(super) fn wait_before(attempt: u32) -> i64 {
    let index = attempt as usize - 2;
    WAITS.get(index).copied().unwrap_or(LATER)
}

/// How often a thread that waits for another one, for an opening or for a
/// [`Turn`], looks at its limits.
pub(super) const POLL: Duration = Duration::from_millis(10);

/// A result that the connection of a session keeps for `once: session`.
#[derive(Clone, Debug)]
pub(super) struct Kept {
    pub output: Value,
    pub changed: Change,
}

/// The results that a connection keeps, by the address of the sequence of
/// the module.
type KeptResults = Mutex<HashMap<usize, Kept>>;

/// A session of a run.
pub(crate) struct Session {
    /// The name of the row that made it, for events.
    pub name: String,
    /// The type, or `None` for the machine of the program.
    ty: Option<&'static dyn SessionType>,
    /// The session that it works through.
    below: Option<Arc<Session>>,
    /// The name of the profile of the session, for messages.
    profile: Option<String>,
    /// The kernel that the machine must report.
    kernel: Option<String>,
    /// The bound settings, or `None` before the step that binds them.
    settings: Mutex<Option<Settings>>,
    state: Mutex<State>,
    changed: Condvar,
    /// The threads that wait for the opening in progress. The thread that
    /// opens tells the clock that they go on, under the lock of `state`.
    waiters: AtomicUsize,
    /// Held by a try of an operation when the type cannot perform several
    /// at the same time.
    exclusive: Arc<Turn>,
    /// Held by an invocation with `once: session`, so that two of them run
    /// one after the other. Every operation has a turn of its own, by the
    /// address of the sequence of the module: an operation can invoke
    /// another one on the same session.
    once: Mutex<HashMap<usize, Arc<Turn>>>,
    /// The results kept on the machine of the program, whose session is
    /// never closed.
    kept: KeptResults,
}

enum State {
    /// Not open.
    Idle,
    /// An operation opens it.
    Opening {
        /// Counts the openings.
        round: u64,
        /// The session lost its connection before.
        lost: bool,
    },
    /// Open.
    Ready(Arc<Open>),
    /// The opening with the number failed. The failure is only one of the
    /// operation that opened the session if `own` is true: a stop of that
    /// operation ended the opening, or the opening had fewer tries than
    /// others have. An operation that waited then opens the session itself.
    Failed {
        round: u64,
        failure: Failure,
        own: bool,
        /// The next opening is still one after a loss: the machine did not
        /// use up its time.
        lost: bool,
    },
}

/// The connection of a session that is open.
pub(super) struct Open {
    /// The number of the opening that gave the connection.
    round: u64,
    connection: Arc<dyn Connection>,
    /// The number of the opening of the session below through which this
    /// one was opened.
    below: Option<u64>,
    /// A call failed with `RCL5304`.
    lost: AtomicBool,
    /// The results of `once: session`.
    kept: KeptResults,
    /// The sessions that were opened through this connection, in the order
    /// of their openings.
    through: Mutex<Vec<Weak<Session>>>,
}

/// A session that is ready, as an operation uses it.
#[derive(Clone)]
pub(super) enum Ready {
    /// The machine of the program.
    Program,
    /// An open connection.
    Open(Arc<Open>),
}

impl Ready {
    /// The machine that the operations work on.
    pub fn machine<'a>(&'a self, program: &'a dyn Machine) -> &'a dyn Machine {
        match self {
            Ready::Program => program,
            Ready::Open(open) => open.connection.machine(),
        }
    }

    fn round(&self) -> Option<u64> {
        match self {
            Ready::Program => None,
            Ready::Open(open) => Some(open.round),
        }
    }

    /// The sessions that work through the connection and are open now, each
    /// one before those that work through it.
    pub fn through(&self) -> Vec<Arc<Session>> {
        let mut all = Vec::new();
        self.collect_through(&mut all);
        all
    }

    fn collect_through(&self, all: &mut Vec<Arc<Session>>) {
        let Ready::Open(open) = self else {
            return;
        };
        let direct: Vec<_> = lock(&open.through)
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        for session in direct {
            // A session that was opened twice through the connection stands
            // there twice.
            if all.iter().any(|s| Arc::ptr_eq(s, &session)) {
                continue;
            }
            if let Some(ready) = session.current() {
                all.push(session);
                ready.collect_through(all);
            }
        }
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("name", &self.name)
            .field("type", &self.ty.map(|t| t.info().name))
            .finish_non_exhaustive()
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A lock that an operation can hold for a long time, given to the threads
/// that wait for it in their order. A thread that waits tells the clock
/// that it waits. The thread that gives the lock up tells the clock that
/// the next one goes on, before it wakes it, so that a scripted clock
/// never moves while a thread that can go on has not woken yet. A wait ends
/// at the limits of the operation, and the thread then leaves the line.
#[derive(Default)]
struct Turn {
    line: Mutex<Line>,
    next: Condvar,
}

/// The tickets of a [`Turn`]: the number handed out, and the tickets of the
/// threads in their order. The first one holds the lock.
#[derive(Default)]
struct Line {
    taken: u64,
    tickets: VecDeque<u64>,
}

/// A [`Turn`] that a thread holds until it drops it.
pub(super) struct Held<'a> {
    turn: Arc<Turn>,
    clock: &'a dyn Clock,
}

impl Turn {
    /// Waits for the turn while `stop` gives no code, and otherwise gives
    /// that code.
    fn hold<'a>(
        self: &Arc<Self>,
        clock: &'a dyn Clock,
        stop: &dyn Fn() -> Option<Code>,
    ) -> Result<Held<'a>, Code> {
        let held = || Held {
            turn: Arc::clone(self),
            clock,
        };
        let mut line = lock(&self.line);
        let ticket = line.taken;
        line.taken += 1;
        line.tickets.push_back(ticket);
        if line.tickets.front() == Some(&ticket) {
            return Ok(held());
        }
        clock.waiting(true);
        loop {
            line = self
                .next
                .wait_timeout(line, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            if line.tickets.front() == Some(&ticket) {
                // The thread that gave the lock up told the clock that this
                // one goes on. Its limits can have passed in the meantime.
                drop(line);
                let held = held();
                return stop().map_or(Ok(held), Err);
            }
            if let Some(code) = stop() {
                line.tickets.retain(|t| *t != ticket);
                clock.waiting(false);
                return Err(code);
            }
        }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut line = lock(&self.turn.line);
        line.tickets.pop_front();
        if !line.tickets.is_empty() {
            self.clock.waiting(false);
        }
        self.turn.next.notify_all();
    }
}

impl Session {
    /// The session of the machine of the program, with the name `name`.
    pub fn program(name: &str) -> Arc<Session> {
        Arc::new(Session::new(name, None, None, None, None))
    }

    fn new(
        name: &str,
        ty: Option<&'static dyn SessionType>,
        below: Option<Arc<Session>>,
        profile: Option<String>,
        kernel: Option<String>,
    ) -> Session {
        Session {
            name: name.to_owned(),
            ty,
            below,
            profile,
            kernel,
            settings: Mutex::new(None),
            state: Mutex::new(State::Idle),
            changed: Condvar::new(),
            waiters: AtomicUsize::new(0),
            exclusive: Arc::default(),
            once: Mutex::default(),
            kept: Mutex::new(HashMap::new()),
        }
    }

    /// Whether the session is the machine of the program.
    pub fn is_program(&self) -> bool {
        self.ty.is_none()
    }

    /// Whether the session is the machine of the program or works through
    /// it.
    pub fn on_program(&self) -> bool {
        self.is_program() || self.below.as_ref().is_some_and(|b| b.on_program())
    }

    /// Binds the settings.
    pub fn bind(&self, settings: Settings) {
        *lock(&self.settings) = Some(settings);
    }

    /// Whether a dry run cannot open the session: a setting of it, or of a
    /// session below it, is unknown (dry-run.md, section 3.3).
    pub fn unknown(&self) -> bool {
        let own = lock(&self.settings)
            .as_ref()
            .is_some_and(Settings::has_unknown);
        own || self.below.as_ref().is_some_and(|b| b.unknown())
    }

    /// The highest level of the settings of the session and of the sessions
    /// below it: what a failure of its opening can quote.
    fn level(&self) -> Level {
        let own = lock(&self.settings)
            .as_ref()
            .map_or(Level::Public, Settings::level);
        own.max(self.below.as_ref().map_or(Level::Public, |b| b.level()))
    }

    /// The type of the session, or `None` for the machine of the program.
    pub fn ty(&self) -> Option<&'static dyn SessionType> {
        self.ty
    }

    /// Holds the session for one try, if its type performs one operation at
    /// a time. If another try holds it, waits while `stop` gives no code, and
    /// otherwise gives that code.
    pub fn exclusive<'a>(
        &self,
        clock: &'a dyn Clock,
        stop: &dyn Fn() -> Option<Code>,
    ) -> Result<Option<Held<'a>>, Code> {
        match self.ty {
            Some(ty) if !ty.info().concurrent => self.exclusive.hold(clock, stop).map(Some),
            _ => Ok(None),
        }
    }

    /// Holds the session for an invocation, with `once: session`, of the
    /// module whose sequence has the address `module`. If another one holds
    /// it, waits as [`Session::exclusive`] does.
    pub fn once<'a>(
        &self,
        module: usize,
        clock: &'a dyn Clock,
        stop: &dyn Fn() -> Option<Code>,
    ) -> Result<Held<'a>, Code> {
        let turn = Arc::clone(lock(&self.once).entry(module).or_default());
        turn.hold(clock, stop)
    }

    /// The connection of the session if it is ready now: open, not lost,
    /// and opened through the connection that the session below has now.
    /// Opens nothing.
    pub fn current(&self) -> Option<Ready> {
        if self.is_program() {
            return Some(Ready::Program);
        }
        let below = match &self.below {
            None => None,
            Some(b) => Some(b.current()?),
        };
        match &*lock(&self.state) {
            State::Ready(open) if fresh(open, below.as_ref()) => {
                Some(Ready::Open(Arc::clone(open)))
            }
            _ => None,
        }
    }

    /// Marks the connection `ready` as lost, if the session still has it. A
    /// session of the type `sudo` has no connection of its own: what was
    /// lost is that of the session below it, on the same system. The
    /// sessions that work through one of them are lost with it. A connection
    /// that the session below made since then stays, and so does a session
    /// that cannot connect again: `local` loses no connection.
    pub fn lose(&self, ready: &Ready) {
        let Ready::Open(open) = ready else {
            return;
        };
        open.lost.store(true, Ordering::SeqCst);
        if let (Some(ty), Some(below)) = (self.ty, &self.below)
            && ty.info().through_target()
            && below.ty.is_none_or(|ty| ty.info().reconnect)
            && let Some(ready) = below.current()
            && ready.round() == open.below
        {
            below.lose(&ready);
        }
    }

    /// The results that the connection `ready` keeps.
    pub fn kept<'a>(&'a self, ready: &'a Ready) -> &'a Mutex<HashMap<usize, Kept>> {
        match ready {
            Ready::Program => &self.kept,
            Ready::Open(open) => &open.kept,
        }
    }

    /// The name of the machine of the session if it is ready now.
    pub fn machine_name(&self, program: &dyn Machine) -> Option<String> {
        self.current()
            .map(|ready| ready.machine(program).name().to_owned())
    }
}

/// Whether `open` is still the connection of its session: not lost, and
/// opened through the connection `below` that the session below has now.
fn fresh(open: &Open, below: Option<&Ready>) -> bool {
    !open.lost.load(Ordering::SeqCst)
        && !open.connection.lost()
        && open.below == below.and_then(Ready::round)
}

/// What an opening needs from the operation that needs the session.
pub(super) struct Need<'a> {
    /// The limits of the try of the operation.
    pub watch: Watch<'a>,
    /// The control of the operation.
    pub control: &'a Control,
    /// The step, for `opening` and for the `waiting` events between two
    /// tries. Inside an operation that is a module, it is the invocation of
    /// that operation ([`Control::operation`]).
    pub step: StepInfo<'a>,
    /// Whether the limits of the operation stand still while a session that
    /// lost its connection is opened again (execution.md, section 3.5).
    pub still: bool,
    /// The moment of the first try after a loss, which counts for all the
    /// sessions that the operation needs.
    pub since: Cell<Option<i64>>,
    /// The time for which the limits stood still, in nanoseconds.
    pub stood: Cell<i64>,
}

impl<'a> Need<'a> {
    /// The limits of an opening: those of the operation, or only those
    /// around it while they stand still.
    fn limits(&self, lost: bool) -> Watch<'a> {
        let own = match self.watch.deadline {
            Some(deadline) if !(lost && self.still) => {
                Some(deadline.saturating_add(self.stood.get()))
            }
            _ => None,
        };
        Watch {
            clock: self.watch.clock,
            deadline: own.into_iter().chain(self.control.limit()).min(),
        }
    }

    /// Does `work`, an opening after a loss, and stops the limits for it.
    pub(super) fn standing<T>(&self, lost: bool, work: impl FnOnce() -> T) -> T {
        if !(lost && self.still) {
            return work();
        }
        let start = self.watch.clock.elapsed();
        let result = work();
        let took = self.watch.clock.elapsed().saturating_sub(start);
        self.stood.set(self.stood.get().saturating_add(took));
        result
    }
}

/// Which rows a closing closes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Which {
    /// Every row that is not required.
    All,
    /// The undeclared rows: at the end of the steps of a group.
    Undeclared,
    /// The managed rows: after the hooks of a group.
    Managed,
}

/// What the undeclared rows of a table work through when their `via` is
/// null: the target of the steps of their sequence.
pub(super) enum Steps {
    /// This session.
    Session(Arc<Session>),
    /// The managed row of the same table that `on` of the group names.
    Own(usize),
}

impl Engine<'_, '_> {
    /// Makes the sessions of the rows of a run of a sequence
    /// (design/runtime.md, section 13.18). `parent` is the run of the
    /// sequence around it, where an address with `outward` above 0 points.
    /// A managed row whose type works through the target and whose `via` is
    /// null works through `outer`, an undeclared one through `steps`. A
    /// required row gets the next session of `using`.
    pub(super) fn make_sessions(
        &self,
        rows: &[SessionRow],
        parent: Option<&Scope<'_>>,
        outer: &Arc<Session>,
        steps: &Steps,
        using: &[Arc<Session>],
    ) -> Vec<Arc<Session>> {
        let mut made: Vec<Arc<Session>> = Vec::with_capacity(rows.len());
        let mut bound = using.iter();
        for row in rows {
            if row.kind == SessionKind::Required {
                let session = bound
                    .next()
                    .expect("the loader matched the bindings of using with the required rows");
                made.push(Arc::clone(session));
                continue;
            }
            let ty = row.ty.expect("a managed or undeclared row has a type");
            if ty.info().program() {
                made.push(Session::program(&row.name));
                continue;
            }
            let below = match row.via {
                Some(SessionAddr::Row { outward: 0, index }) => Some(Arc::clone(&made[index])),
                Some(SessionAddr::Row { outward, index }) => Some(Arc::clone(
                    &parent
                        .expect("a via outward has a sequence around")
                        .session(outward - 1, index),
                )),
                Some(SessionAddr::Own(_)) => unreachable!("only on names a row of its own group"),
                None | Some(SessionAddr::Target) if ty.info().through_target() => {
                    Some(match (row.kind, steps) {
                        (SessionKind::Undeclared, Steps::Session(s)) => Arc::clone(s),
                        (SessionKind::Undeclared, Steps::Own(i)) => Arc::clone(&made[*i]),
                        _ => Arc::clone(outer),
                    })
                }
                None | Some(SessionAddr::Target) => None,
            };
            let session = Session::new(
                &row.name,
                Some(ty),
                below,
                row.profile.clone(),
                row.kernel.clone(),
            );
            // An undeclared session has the defaults of its type.
            if row.kind == SessionKind::Undeclared {
                session.bind(Settings::defaults(ty.info()));
            }
            made.push(Arc::new(session));
        }
        made
    }

    /// Makes `session` ready for a try of an operation, and gives its
    /// connection (design/runtime.md, section 13.18). A failure has the
    /// outcome `notStarted`.
    pub(super) fn ready(&self, session: &Arc<Session>, need: &Need<'_>) -> Result<Ready, Failure> {
        self.ready_by(session, need, TRIES, true)
    }

    /// Makes `session` ready as [`Engine::ready`] does, with at most `tries`
    /// tries for each session that has to be opened, also after a loss.
    pub(super) fn ready_in(
        &self,
        session: &Arc<Session>,
        need: &Need<'_>,
        tries: u32,
    ) -> Result<Ready, Failure> {
        self.ready_by(session, need, tries, false)
    }

    /// How long the `ssh` session that `session` is, or works through, waits
    /// for its machine after a loss, in nanoseconds. 0 for other sessions.
    pub(super) fn patience(&self, session: &Session) -> i64 {
        let own = session
            .ty
            .zip(lock(&session.settings).as_ref())
            .and_then(|(ty, settings)| ty.reconnect_timeout(settings));
        match (own, &session.below) {
            (Some(own), _) => self.env.settings.reconnect.unwrap_or(own),
            (None, Some(below)) => self.patience(below),
            (None, None) => 0,
        }
    }

    /// Makes `session` ready. With `patient`, a session that lost its
    /// connection waits for its machine.
    fn ready_by(
        &self,
        session: &Arc<Session>,
        need: &Need<'_>,
        tries: u32,
        patient: bool,
    ) -> Result<Ready, Failure> {
        let Some(ty) = session.ty else {
            return Ok(Ready::Program);
        };
        if lock(&session.settings).is_none() {
            return Err(Failure::new(
                Code::OPERATION_FAILED,
                Progress::NotStarted,
                say!(
                    "the session {} cannot be opened: its settings were not bound",
                    public(&session.name)
                ),
            ));
        }
        // 1. The session below first. Its failure is the failure of this
        // opening.
        let below = match &session.below {
            None => None,
            Some(b) => Some(self.ready_by(b, need, tries, patient)?),
        };
        // 2. A session that is ready stays as it is. Another thread may be
        // opening it: this one waits for that opening.
        let (round, lost) = {
            let mut state = lock(&session.state);
            loop {
                match &*state {
                    State::Ready(open) if fresh(open, below.as_ref()) => {
                        return Ok(Ready::Open(Arc::clone(open)));
                    }
                    State::Ready(open)
                        if !ty.info().reconnect
                            && (open.lost.load(Ordering::SeqCst) || open.connection.lost()) =>
                    {
                        return Err(Failure::new(
                            Code::CONNECTION_LOST,
                            Progress::NotStarted,
                            say!(
                                "the connection of the session {} was lost, and its type cannot connect again",
                                public(&session.name)
                            ),
                        ));
                    }
                    State::Opening { round, lost } => {
                        let (round, lost) = (*round, *lost);
                        state = need.standing(lost, || {
                            self.wait_opening(session, state, round, need, lost)
                        })?;
                        if let State::Failed {
                            round: r,
                            failure,
                            own: false,
                            ..
                        } = &*state
                            && *r == round
                        {
                            return Err(failure.clone());
                        }
                    }
                    State::Idle | State::Ready(_) | State::Failed { .. } => {
                        let (round, lost) = match &*state {
                            State::Ready(open) => (open.round + 1, patient),
                            State::Failed { round, lost, .. } => (round + 1, *lost && patient),
                            _ => (1, false),
                        };
                        *state = State::Opening { round, lost };
                        break (round, lost);
                    }
                }
            }
        };
        // 3 and 4. The tries, outside the lock.
        let result = need.standing(lost, || {
            self.open(session, ty, round, below.as_ref(), need, tries, lost)
        });
        if let (Err((failure, _)), Some(b), Some(ready)) = (&result, &session.below, &below)
            && failure.code == Code::CONNECTION_LOST
        {
            b.lose(ready);
        }
        let mut state = lock(&session.state);
        let ended = match result {
            Ok(open) => {
                if let Some(Ready::Open(below)) = &below {
                    lock(&below.through).push(Arc::downgrade(session));
                }
                *state = State::Ready(Arc::clone(&open));
                Ok(Ready::Open(open))
            }
            Err((failure, own)) => {
                *state = State::Failed {
                    round,
                    failure: failure.clone(),
                    own,
                    lost: lost && own,
                };
                Err(failure)
            }
        };
        // The threads that waited for this opening go on.
        for _ in 0..session.waiters.swap(0, Ordering::SeqCst) {
            self.env.clock.waiting(false);
        }
        session.changed.notify_all();
        ended
    }

    /// Waits until the opening `round` of another thread ends, within the
    /// limits of the operation of this thread.
    fn wait_opening<'s>(
        &self,
        session: &'s Session,
        mut state: MutexGuard<'s, State>,
        round: u64,
        need: &Need<'_>,
        lost: bool,
    ) -> Result<MutexGuard<'s, State>, Failure> {
        let clock = self.env.clock;
        let limits = need.limits(lost);
        clock.waiting(true);
        session.waiters.fetch_add(1, Ordering::SeqCst);
        loop {
            // The thread that opened told the clock that this one goes on.
            if !matches!(&*state, State::Opening { round: r, .. } if *r == round) {
                return Ok(state);
            }
            if limits.passed() || self.stop_of(need.control).is_some() {
                session.waiters.fetch_sub(1, Ordering::SeqCst);
                clock.waiting(false);
                return Err(self.stopped(session, need));
            }
            state = session
                .changed
                .wait_timeout(state, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// The failure of an opening that a stop ended: `RCL5003` or `RCL5004`
    /// by the control, whatever the try reported (design/runtime.md,
    /// section 13.20). Nothing of the operation started.
    fn stopped(&self, session: &Session, need: &Need<'_>) -> Failure {
        let code = self.stop_of(need.control).unwrap_or(Code::TIMEOUT);
        let name = public(&session.name);
        let message = if code == Code::TIMEOUT {
            say!("the deadline passed while the session {} was opened", name)
        } else {
            say!("the run was canceled while the session {} was opened", name)
        };
        Failure::new(code, Progress::NotStarted, message)
    }

    /// Waits before the try `attempt` of an opening, whose number is above 1.
    /// `left` is what is left of the time after a loss.
    pub(super) fn wait_again(
        &self,
        session: &Session,
        need: &Need<'_>,
        attempt: u32,
        left: i64,
        lost: bool,
    ) -> Result<(), Failure> {
        let wait = wait_before(attempt);
        self.env.event(&Event::Waiting {
            time: self.env.clock.now(),
            step: need.step,
            attempt: attempt - 1,
            wait,
            session: Some(&session.name),
            remaining: Some(left).filter(|left| *left > 0),
        });
        match need.limits(lost).wait(wait) {
            Waited::Done => Ok(()),
            _ => Err(self.stopped(session, need)),
        }
    }

    /// The tries of one opening, at most `tries`, and after a loss more, until
    /// the time of the session is over. Gives the connection, or the failure
    /// and whether it is one of this operation only.
    #[allow(clippy::too_many_arguments, reason = "the parts of one opening")]
    fn open(
        &self,
        session: &Session,
        ty: &'static dyn SessionType,
        round: u64,
        below: Option<&Ready>,
        need: &Need<'_>,
        tries: u32,
        lost: bool,
    ) -> Result<Arc<Open>, (Failure, bool)> {
        let settings = lock(&session.settings)
            .clone()
            .expect("the settings were bound before the opening");
        let below_arg = match below {
            None => Below::None,
            Some(Ready::Program) => Below::Program(self.env.target),
            Some(Ready::Open(open)) => Below::Open(&*open.connection),
        };
        let limits = need.limits(lost);
        let stop = |engine: &Self| limits.passed() || engine.stop_of(need.control).is_some();
        // What is left of the time after a loss.
        let clock = self.env.clock;
        let left = || match lost {
            true => {
                let since = need.since.get().unwrap_or_else(|| clock.elapsed());
                need.since.set(Some(since));
                let passed = clock.elapsed().saturating_sub(since);
                self.patience(session).saturating_sub(passed).max(0)
            }
            false => 0,
        };
        left();
        for attempt in 1.. {
            if attempt > 1 {
                self.wait_again(session, need, attempt, left(), lost)
                    .map_err(|failure| (failure, true))?;
            }
            // No try starts under a control that is stopped.
            if stop(self) {
                return Err((self.stopped(session, need), true));
            }
            let opened = self.env.provider.open(ty, &settings, below_arg, &limits);
            self.env.event(&Event::Opening {
                time: self.env.clock.now(),
                at: need.step.at,
                path: need.step.path,
                session: &session.name,
                machine: &opened.machine,
            });
            match opened.connection {
                Ok(connection) => {
                    if let Some(failure) =
                        mismatch(session, ty, &opened.machine, connection.machine())
                    {
                        // Gives the connection up: the type ends it with
                        // its last reference. The session was never open,
                        // so no `closed` event reports it.
                        drop(connection);
                        return Err((failure, false));
                    }
                    return Ok(Arc::new(Open {
                        round,
                        connection,
                        below: below.and_then(Ready::round),
                        lost: AtomicBool::new(false),
                        kept: Mutex::new(HashMap::new()),
                        through: Mutex::new(Vec::new()),
                    }));
                }
                Err(_) if stop(self) => return Err((self.stopped(session, need), true)),
                Err(failure)
                    if failure.code == Code::HOST_UNREACHABLE
                        && (attempt < tries || lost && left() >= wait_before(attempt + 1)) => {}
                Err(mut failure) => {
                    let own = failure.code == Code::HOST_UNREACHABLE && tries < TRIES;
                    // The failure of an opening has the outcome notStarted
                    // (sessions.md, section 6.1). Its message belongs to the
                    // settings, whose level the operation does not know. A
                    // private module can have given them a value too.
                    failure.progress = Progress::NotStarted;
                    failure.message = failure
                        .message
                        .for_step(self.level(session.level()), self.hidden())
                        .into();
                    return Err((failure, own));
                }
            }
        }
        unreachable!("the time of an opening ends")
    }

    /// Closes the sessions of `rows` that `which` names, in the reverse
    /// order of the rows (design/runtime.md, section 13.18). A session
    /// that is ready is closed and reports `closed`; a session that is not
    /// open, or whose connection was lost, reports nothing. A required row
    /// is never closed: its owner closes it.
    pub(super) fn close_sessions(
        &self,
        rows: &[SessionRow],
        sessions: &[Arc<Session>],
        which: Which,
    ) {
        for (row, session) in rows.iter().zip(sessions).rev() {
            let wanted = match (which, row.kind) {
                (_, SessionKind::Required) => false,
                (Which::All, _) => true,
                (Which::Undeclared, kind) => kind == SessionKind::Undeclared,
                (Which::Managed, kind) => kind == SessionKind::Managed,
            };
            if !wanted || session.is_program() {
                continue;
            }
            let current = session.current();
            let mut state = lock(&session.state);
            let open = match std::mem::replace(&mut *state, State::Idle) {
                State::Ready(open) => open,
                _ => continue,
            };
            drop(state);
            let Some(Ready::Open(current)) = current else {
                continue;
            };
            if !Arc::ptr_eq(&current, &open) {
                continue;
            }
            let machine = open.connection.machine().name().to_owned();
            let error = open
                .connection
                .close()
                .err()
                .map(|why| Message::from(why).shown(self.level(session.level())));
            self.env.event(&Event::Closed {
                time: self.env.clock.now(),
                session: &session.name,
                machine: &machine,
                error: error.as_ref(),
            });
        }
    }

    /// The session at `addr` for a step of the sequence whose run is
    /// `scope`, under `control`.
    pub(super) fn session_at(
        &self,
        addr: SessionAddr,
        scope: &Scope<'_>,
        control: &Control,
    ) -> Arc<Session> {
        match addr {
            SessionAddr::Target => Arc::clone(control.target()),
            SessionAddr::Row { outward, index } => scope.session(outward, index),
            SessionAddr::Own(_) => unreachable!("only on names a row of its own group"),
        }
    }
}

/// The failure of a connection to `machine` whose machine reports another
/// kernel than the profile of the session expects: `RCL5307`, which is never
/// tried again (design/runtime.md, section 13.18). A row without a kernel,
/// and a machine that gives none, compare nothing.
fn mismatch(
    session: &Session,
    ty: &'static dyn SessionType,
    machine: &str,
    connected: &dyn Machine,
) -> Option<Failure> {
    let expected = session.kernel.as_deref()?;
    let reported = connected.kernel()?;
    if reported == expected {
        return None;
    }
    let profile = session.profile.as_deref().unwrap_or(expected);
    let mut message = say!(
        "the machine {} reports the kernel {}, and the profile {} of the session {} expects {}",
        public(machine),
        public(reported),
        public(profile),
        public(&session.name),
        public(expected)
    );
    let info = ty.info();
    if let Profile::Argument(index) = info.profile
        && let Some(setting) = info.settings.get(index)
    {
        message = say!(
            "{}; the setting {} of the session names its profile",
            message,
            public(setting.name)
        );
    }
    Some(Failure::new(
        Code::SYSTEM_MISMATCH,
        Progress::NotStarted,
        message,
    ))
}
