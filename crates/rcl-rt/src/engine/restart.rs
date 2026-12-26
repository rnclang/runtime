//! What the engine gives to an operation that works on the session of its
//! try: `reboot` ends it with its system and opens it again, and `exec`
//! waits for the machine of a process that goes on after its connection was
//! lost (design/runtime.md, section 13.18).

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::exec::LOSSES;
use super::op::SystemSession;
use super::run::Engine;
use super::session::{Need, Ready, Session, TRIES, lock, wait_before};
use crate::clock::Watch;
use crate::diag::Code;
use crate::host::{ExecResult, Failure, Fate, Kept, OpScope, Progress, Stream};
use crate::message::public;
use crate::say;

/// The session of a try, as `reboot` and `exec` use it.
pub(super) struct Target<'a, 'e, 'r> {
    engine: &'a Engine<'e, 'r>,
    session: &'a Arc<Session>,
    need: Need<'a>,
    /// The operation of the try.
    op: OpScope<'a>,
    /// The connection that the calls of the try use.
    ready: Mutex<Option<Ready>>,
    /// The sessions that worked through the connection when the restart
    /// began.
    through: Mutex<Vec<Arc<Session>>>,
    /// If the try waited for a process that its machine kept, or nobody saw
    /// the end of such a process: for how long the machine was away, in
    /// nanoseconds.
    waited: Cell<Option<i64>>,
    /// Since when the machine of a kept process has not answered for it, as
    /// a value of [`Clock::elapsed`](crate::clock::Clock::elapsed), and how
    /// often it was asked in that time.
    silent: Cell<Option<(i64, u32)>>,
}

impl<'a, 'e, 'r> Target<'a, 'e, 'r> {
    /// The session `session` of a try of the operation `op` with the limits
    /// `need`. `ready` is the connection that the try opened. Another
    /// operation can have replaced it in the session since then.
    pub fn new(
        engine: &'a Engine<'e, 'r>,
        session: &'a Arc<Session>,
        need: Need<'a>,
        op: OpScope<'a>,
        ready: Option<Ready>,
    ) -> Target<'a, 'e, 'r> {
        Target {
            engine,
            session,
            need,
            op,
            ready: Mutex::new(ready.or_else(|| session.current())),
            through: Mutex::new(Vec::new()),
            waited: Cell::new(None),
            silent: Cell::new(None),
        }
    }

    /// If the try waited for a process that its machine kept, or nobody saw
    /// the end of such a process: for how long the machine was away, in
    /// nanoseconds.
    pub fn waited(&self) -> Option<i64> {
        self.waited.get()
    }

    /// Marks the connection of the calls of the try as lost.
    fn lose(&self) {
        if let Some(ready) = lock(&self.ready).take() {
            self.session.lose(&ready);
        }
    }

    /// The connection that the session has now.
    fn current(&self) -> Result<Ready, Failure> {
        self.session.current().ok_or_else(|| {
            Failure::new(
                Code::CONNECTION_LOST,
                Progress::NotStarted,
                say!(
                    "the connection of the session {} was lost",
                    public(&self.session.name)
                ),
            )
        })
    }
}

impl SystemSession for Target<'_, '_, '_> {
    fn patience(&self) -> Option<Duration> {
        u64::try_from(self.engine.patience(self.session))
            .ok()
            .filter(|n| *n > 0)
            .map(Duration::from_nanos)
    }

    fn resume(
        &self,
        mut kept: Kept,
        deadline: Option<i64>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        self.lose();
        // The process goes on while its machine is away, so its own
        // deadline does not end the wait.
        let clock = self.need.watch.clock;
        // The time of the session counts until the machine has answered for
        // the process. A machine that only accepts the login does not start
        // it again.
        let (since, asked) = self.silent.get().unwrap_or((clock.elapsed(), 0));
        self.silent.set(Some((since, asked + 1)));
        let patience = self.engine.patience(self.session);
        let until = since.saturating_add(patience);
        kept.until = Some(until);
        let need = Need {
            watch: Watch {
                clock,
                deadline: None,
            },
            control: self.need.control,
            step: self.need.step,
            still: true,
            since: Cell::new(Some(since)),
            stood: Cell::new(0),
        };
        if asked > 0 {
            let left = until.saturating_sub(clock.elapsed());
            if left < wait_before(asked + 1) {
                let time = Duration::from_nanos(u64::try_from(patience).unwrap_or(0));
                let why = say!(
                    "it accepts the login, but did not answer within {}s",
                    public(time.as_secs_f64())
                );
                let fate = Fate::Away(why);
                return Ok(ExecResult::lost(kept, Code::CONNECTION_LOST, fate));
            }
            let wait = || {
                let attempt = asked + 1;
                self.engine
                    .wait_again(self.session, &need, attempt, left, true)
            };
            if let Err(failure) = need.standing(true, wait) {
                let fate = Fate::Away(failure.message);
                return Ok(ExecResult::lost(kept, failure.code, fate));
            }
        }
        let mut losses = 0;
        let ready = loop {
            let ready = self.engine.ready(self.session, &need);
            // The session below can have lost its connection too and show it
            // only now. The next opening starts with that one.
            match &ready {
                Err(failure)
                    if failure.code == Code::CONNECTION_LOST
                        && losses < LOSSES
                        && clock.elapsed() < until =>
                {
                    losses += 1;
                }
                _ => break ready,
            }
        };
        let before = self.waited.get().unwrap_or(0);
        self.waited
            .set(Some(before.saturating_add(need.stood.get())));
        let ready = match ready {
            Ok(ready) => ready,
            Err(failure) => {
                let code = match failure.code {
                    // The machine is away: the connection is still the one
                    // that was lost.
                    Code::HOST_UNREACHABLE => Code::CONNECTION_LOST,
                    code => code,
                };
                return Ok(ExecResult::lost(kept, code, Fate::Away(failure.message)));
            }
        };
        let result = {
            let machine = ready.machine(self.engine.env.target);
            let scoped = machine.scoped(self.op);
            let late = Watch {
                clock,
                deadline: self.need.control.limit(),
            };
            scoped.as_deref().unwrap_or(machine).resume(
                kept,
                &Watch { clock, deadline },
                &late,
                output,
            )
        };
        *lock(&self.ready) = Some(ready);
        match &result {
            Ok(result) if let Fate::Kept(kept) = &result.fate => {
                if kept.until.is_none() {
                    self.silent.set(None);
                }
                self.lose();
            }
            _ => self.silent.set(None),
        }
        result
    }

    fn unseen(&self) {
        self.waited.set(self.waited.get().or(Some(0)));
    }

    fn boot_id(&self) -> Result<String, Failure> {
        let ready = self.current()?;
        let result = ready
            .machine(self.engine.env.target)
            .boot_id(&self.need.watch);
        if let Err(failure) = &result
            && failure.code == Code::CONNECTION_LOST
        {
            self.session.lose(&ready);
        }
        result
    }

    fn restart(&self) -> Result<(), Failure> {
        let ready = self.current()?;
        *lock(&self.through) = ready.through();
        let result = ready
            .machine(self.engine.env.target)
            .reboot(&self.need.watch);
        match result {
            Err(failure)
                if failure.code != Code::CONNECTION_LOST
                    || failure.progress == Progress::NotStarted =>
            {
                Err(failure)
            }
            _ => {
                self.session.lose(&ready);
                Ok(())
            }
        }
    }

    fn is_open(&self) -> bool {
        self.session.current().is_some()
    }

    fn open(&self) -> Result<(), Failure> {
        self.engine
            .ready_in(self.session, &self.need, 1)
            .map(|_| ())
    }

    fn reopen(&self) -> Result<(), Failure> {
        for session in std::mem::take(&mut *lock(&self.through)) {
            self.engine.ready_in(&session, &self.need, TRIES)?;
        }
        Ok(())
    }
}
