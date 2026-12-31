//! The control: what the function that runs a sequence passes down to
//! everything that it starts (design/runtime.md, section 13.8).
//!
//! A control holds the path for events, whether the sequence is inside an
//! operation that is a module, the target, the deadlines of the groups and
//! module invocations around, and the end of a cleanup. A control is stopped when
//! the run is canceled, or one of its deadlines or its cleanup has passed.
//! A step, an iteration and a try start only under a control that is not
//! stopped, and a try runs until the earliest moment of its control.
//!
//! A cleanup control that starts after the cancellation is not stopped by
//! it: the cancellation does not end the cleanup that it started. An abort
//! stops every control.

use std::sync::Arc;

use super::session::Session;
use super::tries::{Key, Place, Tries};
use crate::clock::Cancellation;
use crate::diag::Code;
use crate::event::{Around, StepInfo};
use crate::value::Value;

/// The control of a run of a sequence.
#[derive(Clone, Debug, Default)]
pub(super) struct Control {
    /// The groups, module invocations and hooks around a step, for events
    /// (events.md, section 2).
    path: Arc<[Around]>,
    /// The sequence is inside an operation that is a module: no step
    /// reports an event, and no invocation has a default deadline.
    pub quiet: bool,
    /// The target: the session that an operation without a `target` row
    /// works on (design/runtime.md, section 13.17). Only a control that
    /// the run did not start has none.
    target: Option<Arc<Session>>,
    /// The outermost operation that is a module around the sequence.
    operation: Option<Arc<Composed>>,
    /// The deadlines of the groups and module invocations around, as
    /// values of [`Clock::elapsed`](crate::clock::Clock).
    deadlines: Vec<i64>,
    /// The moment until which a cleanup may run, or `None` outside a
    /// cleanup.
    cleanup: Option<i64>,
    /// The control is a cleanup control that started after the
    /// cancellation of the run.
    after_cancel: bool,
    /// A step in the state planned or unknown stands before the steps of
    /// this control, in their sequence or in one around it (dry-run.md,
    /// section 6).
    pub after_left_out: bool,
    /// The innermost step with several tries around the sequence.
    tries: Option<Arc<Tries>>,
    /// The steps between the outermost step with several tries and the
    /// sequence, also those inside an operation that is a module.
    place: Option<Place>,
}

/// An execution of an operation that is a module, as its events name it.
#[derive(Debug)]
pub(super) struct Composed {
    /// Its position, and its iteration.
    pub step: Around,
    /// Its name.
    pub name: String,
    /// Its title, if it has one.
    pub title: Option<String>,
}

impl Control {
    /// The control of the steps of the group, the module or the hook
    /// `around`. A quiet control stays as it is: its steps have no events.
    /// `key` is the key of an iteration over a map as it is, also where
    /// `around` does not show it.
    pub fn deeper(&self, around: Around, key: Option<&Value>) -> Control {
        let place = self.placed(&around, key);
        let path = if self.quiet {
            Arc::clone(&self.path)
        } else {
            self.path.iter().cloned().chain([around]).collect()
        };
        Control {
            path,
            place,
            ..self.clone()
        }
    }

    /// The place of the steps inside `around`. Only tries need it.
    fn placed(&self, around: &Around, key: Option<&Value>) -> Option<Place> {
        self.tries.as_ref()?;
        let entry = (around.at.clone(), around.index, key.cloned().map(Key));
        let place = self.place.iter().flat_map(|place| place.iter().cloned());
        Some(place.chain([entry]).collect())
    }

    /// The same control for the steps inside the tries `tries`.
    pub fn with_tries(&self, tries: Arc<Tries>) -> Control {
        Control {
            tries: Some(tries),
            ..self.clone()
        }
    }

    /// The innermost tries around the sequence, and its place in them.
    pub fn tries(&self) -> Option<&Arc<Tries>> {
        self.tries.as_ref()
    }

    /// The same, or an empty place outside of all tries.
    pub fn known_place(&self) -> Place {
        self.place.clone().unwrap_or_else(|| Arc::from([]))
    }

    /// The place of the sequence in the tries around it.
    ///
    /// # Panics
    ///
    /// If the sequence is in no tries.
    pub fn place(&self) -> &Place {
        self.place
            .as_ref()
            .expect("a sequence in tries has a place")
    }

    /// The groups, module invocations and hooks around a step.
    pub fn path(&self) -> &[Around] {
        &self.path
    }

    /// The same control with the target `target`.
    pub fn with_target(&self, target: Arc<Session>) -> Control {
        Control {
            target: Some(target),
            ..self.clone()
        }
    }

    /// The target.
    ///
    /// # Panics
    ///
    /// If the control has none: the run gives the first control its
    /// target, and every other control is a copy.
    pub fn target(&self) -> &Arc<Session> {
        self.target.as_ref().expect("a control has a target")
    }

    /// This control for a handler of a scope that ended, whose control was
    /// `kept`: the path, the target and the operation around are those of
    /// that scope, and the deadlines are those of this one.
    pub fn for_kept(&self, kept: &Control) -> Control {
        Control {
            path: Arc::clone(&kept.path),
            quiet: kept.quiet,
            target: kept.target.clone(),
            operation: kept.operation.clone(),
            place: kept.place.clone(),
            ..self.clone()
        }
    }

    /// The same control with one more deadline.
    pub fn with_deadline(&self, deadline: Option<i64>) -> Control {
        let mut control = self.clone();
        control.deadlines.extend(deadline);
        control
    }

    /// The same control for steps that follow left-out work.
    pub fn after_left_out(&self) -> Control {
        Control {
            after_left_out: true,
            ..self.clone()
        }
    }

    /// The same control, quiet, inside `operation`.
    pub fn quiet(&self, operation: Composed, key: Option<&Value>) -> Control {
        Control {
            quiet: true,
            place: self.placed(&operation.step, key),
            operation: self.operation.clone().or(Some(Arc::new(operation))),
            ..self.clone()
        }
    }

    /// The outermost operation that is a module around the sequence, if
    /// there is one: the step of the events of a session that a step inside
    /// it opens (design/runtime.md, section 13.20).
    pub fn operation(&self) -> Option<StepInfo<'_>> {
        let operation = self.operation.as_deref()?;
        Some(StepInfo {
            composed: true,
            title: operation.title.as_deref(),
            index: operation.step.index,
            key: operation.step.key.as_ref(),
            ..StepInfo::new(&operation.step.at, &operation.name, &self.path)
        })
    }

    /// The earliest moment of the control: of its deadlines and its
    /// cleanup.
    pub fn limit(&self) -> Option<i64> {
        self.deadlines.iter().copied().chain(self.cleanup).min()
    }

    /// The code of the stop if the control is stopped at `now`, when the
    /// cancellation of the run is `run`: `RCL5004` when the run is canceled
    /// or the cleanup has passed, `RCL5003` when a deadline has passed. A
    /// cancellation wins if both hold.
    pub fn stopped(&self, now: i64, run: Cancellation) -> Option<Code> {
        let canceled = match run {
            Cancellation::Running => false,
            Cancellation::Canceled(_) => !self.after_cancel,
            Cancellation::Aborted(_) => true,
        };
        if canceled || self.cleanup.is_some_and(|c| c <= now) {
            Some(Code::CANCELED)
        } else if self.deadlines.iter().any(|&d| d <= now) {
            Some(Code::TIMEOUT)
        } else {
            None
        }
    }

    /// The end of its cleanup, or `None` outside a cleanup.
    pub fn cleanup(&self) -> Option<i64> {
        self.cleanup
    }

    /// Whether the control is a cleanup control that started after the
    /// cancellation: its blocking calls wait on
    /// [`InCleanup`](crate::clock::InCleanup).
    pub fn after_cancel(&self) -> bool {
        self.after_cancel
    }

    /// The control for the hooks of an execution whose control is stopped
    /// at `now`: the deadlines that passed no longer count, and the cleanup
    /// ends `limit` after the stop. A cleanup that runs already keeps its
    /// end if it is earlier, so a second stop never gives a cleanup more
    /// time (execution.md, section 8). `ran` is the end of a cleanup that
    /// ran inside the execution: if the stop came before that end, the stop
    /// came during that cleanup, and its end holds too.
    ///
    /// A cancellation that stops the control is a stop at its moment.
    pub fn for_cleanup(
        &self,
        now: i64,
        limit: i64,
        ran: Option<i64>,
        run: Cancellation,
    ) -> Control {
        let passed = self.deadlines.iter().copied().filter(|&d| d <= now).min();
        let canceled = run.moment().filter(|_| !self.after_cancel);
        let stop = passed.into_iter().chain(canceled).min().unwrap_or(now);
        let mut end = stop.saturating_add(limit);
        if let Some(ran) = ran.filter(|&ran| stop < ran) {
            end = end.min(ran);
        }
        Control {
            path: Arc::clone(&self.path),
            quiet: self.quiet,
            target: self.target.clone(),
            operation: self.operation.clone(),
            deadlines: self
                .deadlines
                .iter()
                .copied()
                .filter(|&d| d > now)
                .collect(),
            cleanup: Some(self.cleanup.map_or(end, |c| c.min(end))),
            after_cancel: self.after_cancel || run != Cancellation::Running,
            after_left_out: self.after_left_out,
            tries: self.tries.clone(),
            place: self.place.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: Cancellation = Cancellation::Running;

    /// A cancellation stops every control, except a cleanup control that
    /// started after it. An abort stops that one too.
    #[test]
    fn a_cancellation_stops_what_it_did_not_start() {
        let control = Control::default().with_deadline(Some(100));
        let canceled = Cancellation::Canceled(40);
        assert_eq!(control.stopped(50, canceled), Some(Code::CANCELED));
        let cleanup = control.for_cleanup(50, 30, None, canceled);
        // The stop is the moment of the cancellation.
        assert_eq!(cleanup.limit(), Some(70));
        assert!(cleanup.after_cancel());
        assert_eq!(cleanup.stopped(60, canceled), None);
        assert_eq!(cleanup.stopped(70, canceled), Some(Code::CANCELED));
        assert_eq!(
            cleanup.stopped(60, Cancellation::Aborted(40)),
            Some(Code::CANCELED)
        );
    }

    /// A cancellation during the cleanup after a deadline stops that
    /// cleanup, and the next one ends no later (deadlines.yaml, case 4).
    #[test]
    fn a_cancellation_during_a_cleanup_gives_no_more_time() {
        let after_deadline = Control::default()
            .with_deadline(Some(60))
            .for_cleanup(60, 30, None, RUNNING);
        assert_eq!(after_deadline.limit(), Some(90));
        let canceled = Cancellation::Canceled(75);
        assert_eq!(after_deadline.stopped(75, canceled), Some(Code::CANCELED));
        let again = after_deadline.for_cleanup(75, 30, None, canceled);
        assert_eq!(again.limit(), Some(90));
        assert_eq!(again.stopped(80, canceled), None);
    }

    #[test]
    fn a_control_is_stopped_by_its_earliest_moment() {
        let control = Control::default()
            .with_deadline(Some(100))
            .with_deadline(None)
            .with_deadline(Some(50));
        assert_eq!(control.limit(), Some(50));
        let rows = [
            (49, None),
            (50, Some(Code::TIMEOUT)),
            (100, Some(Code::TIMEOUT)),
        ];
        for (now, want) in rows {
            assert_eq!(control.stopped(now, RUNNING), want, "{now}");
        }
    }

    #[test]
    fn a_cleanup_keeps_the_deadlines_that_did_not_pass() {
        let control = Control::default()
            .with_deadline(Some(1_000))
            .with_deadline(Some(50));
        let cleanup = control.for_cleanup(60, 30, None, RUNNING);
        assert_eq!(cleanup.stopped(60, RUNNING), None);
        assert_eq!(cleanup.limit(), Some(80));
        assert_eq!(cleanup.stopped(80, RUNNING), Some(Code::CANCELED));
        // A deadline that passes during the cleanup stops it with its own
        // code, and the cleanup after it does not end later.
        let control = Control::default()
            .with_deadline(Some(70))
            .for_cleanup(60, 30, None, RUNNING);
        assert_eq!(control.limit(), Some(70));
        assert_eq!(control.stopped(70, RUNNING), Some(Code::TIMEOUT));
        let again = control.for_cleanup(75, 30, None, RUNNING);
        assert_eq!(again.limit(), Some(90));
        assert_eq!(again.stopped(85, RUNNING), None);
    }

    /// A cleanup that ran inside an execution bounds the hooks of the
    /// execution if their stop came while it ran, and not otherwise.
    #[test]
    fn a_cleanup_that_ran_inside_bounds_a_stop_during_it() {
        let control = Control::default().with_deadline(Some(70));
        let rows = [
            // The stop at 70 came during the cleanup that ran until 90.
            (Some(90), Some(90)),
            // That cleanup had ended at 60 when the stop came.
            (Some(60), Some(100)),
            (None, Some(100)),
        ];
        for (ran, want) in rows {
            assert_eq!(
                control.for_cleanup(90, 30, ran, RUNNING).limit(),
                want,
                "{ran:?}"
            );
        }
    }
}
