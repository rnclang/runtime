//! The control: what the function that runs a sequence passes down to
//! everything that it starts (design/runtime.md, section 13.8).
//!
//! A control holds the depth for events, whether the sequence is inside an
//! operation that is a module, the deadlines of the groups and module
//! invocations around, and the end of a cleanup. A control is stopped when
//! one of its deadlines or its cleanup has passed. A step, an iteration
//! and a try start only under a control that is not stopped, and a try runs
//! until the earliest moment of its control.

use crate::diag::Code;

/// The control of a run of a sequence.
#[derive(Clone, Debug, Default)]
pub(super) struct Control {
    /// The number of groups, module invocations and hooks around a step,
    /// for events (events.md, section 3).
    pub depth: usize,
    /// The sequence is inside an operation that is a module: no step
    /// reports an event, and no invocation has a default deadline.
    pub quiet: bool,
    /// The deadlines of the groups and module invocations around, as
    /// values of [`Clock::elapsed`](crate::clock::Clock).
    deadlines: Vec<i64>,
    /// The moment until which a cleanup may run, or `None` outside a
    /// cleanup.
    cleanup: Option<i64>,
}

impl Control {
    /// The control of the steps of a group, a module or a hook: one level
    /// deeper.
    pub fn deeper(&self) -> Control {
        Control {
            depth: self.depth + 1,
            ..self.clone()
        }
    }

    /// The same control with one more deadline.
    pub fn with_deadline(&self, deadline: Option<i64>) -> Control {
        let mut control = self.clone();
        control.deadlines.extend(deadline);
        control
    }

    /// The same control, quiet.
    pub fn quiet(&self) -> Control {
        Control {
            quiet: true,
            ..self.clone()
        }
    }

    /// The earliest moment of the control: of its deadlines and its
    /// cleanup.
    pub fn limit(&self) -> Option<i64> {
        self.deadlines.iter().copied().chain(self.cleanup).min()
    }

    /// The code of the stop if the control is stopped at `now`: `RCL5004`
    /// when the cleanup has passed, `RCL5003` when a deadline has passed.
    /// A cancellation wins if both hold.
    pub fn stopped(&self, now: i64) -> Option<Code> {
        if self.cleanup.is_some_and(|c| c <= now) {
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

    /// The control for the hooks of an execution whose control is stopped
    /// at `now`: the deadlines that passed no longer count, and the cleanup
    /// ends `limit` after the stop. A cleanup that runs already keeps its
    /// end if it is earlier, so a second stop never gives a cleanup more
    /// time (execution.md, section 8). `ran` is the end of a cleanup that
    /// ran inside the execution: if the stop came before that end, the stop
    /// came during that cleanup, and its end holds too.
    pub fn for_cleanup(&self, now: i64, limit: i64, ran: Option<i64>) -> Control {
        let passed = self.deadlines.iter().copied().filter(|&d| d <= now).min();
        let stop = passed.unwrap_or(now);
        let mut end = stop.saturating_add(limit);
        if let Some(ran) = ran.filter(|&ran| stop < ran) {
            end = end.min(ran);
        }
        Control {
            depth: self.depth,
            quiet: self.quiet,
            deadlines: self
                .deadlines
                .iter()
                .copied()
                .filter(|&d| d > now)
                .collect(),
            cleanup: Some(self.cleanup.map_or(end, |c| c.min(end))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert_eq!(control.stopped(now), want, "{now}");
        }
    }

    #[test]
    fn a_cleanup_keeps_the_deadlines_that_did_not_pass() {
        let control = Control::default()
            .with_deadline(Some(1_000))
            .with_deadline(Some(50));
        let cleanup = control.for_cleanup(60, 30, None);
        assert_eq!(cleanup.stopped(60), None);
        assert_eq!(cleanup.limit(), Some(80));
        assert_eq!(cleanup.stopped(80), Some(Code::CANCELED));
        // A deadline that passes during the cleanup stops it with its own
        // code, and the cleanup after it does not end later.
        let control = Control::default()
            .with_deadline(Some(70))
            .for_cleanup(60, 30, None);
        assert_eq!(control.limit(), Some(70));
        assert_eq!(control.stopped(70), Some(Code::TIMEOUT));
        let again = control.for_cleanup(75, 30, None);
        assert_eq!(again.limit(), Some(90));
        assert_eq!(again.stopped(85), None);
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
            assert_eq!(control.for_cleanup(90, 30, ran).limit(), want, "{ran:?}");
        }
    }
}
