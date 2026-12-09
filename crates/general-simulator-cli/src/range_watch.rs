//! A block asked for something it cannot represent, noticed once (#63).
//!
//! Two blocks answer an impossible request with a clamp and say nothing: `kind=pwm` and
//! `kind=pspwm` clamp their duty to $[0, 1]$, and `kind=table` holds its nearest endpoint's `y`
//! for a read outside its first and last `x`. Neither clamp is wrong -- it is the documented
//! behaviour, and this module changes none of it -- but each turns a mistake upstream into a
//! waveform that looks like a working circuit. So the first time each block is asked for such a
//! value, the run says so: one L4 `warning` record and one stderr line, built by
//! [`diagnostic::Diagnostic::duty_out_of_range`] and
//! [`diagnostic::Diagnostic::table_input_out_of_range`].
//!
//! # Why here and not in the runtime
//!
//! `sample-period-below-step` (#183) is raised by the runtime and travels to the CLI as a
//! `BlockReport`, which carries a sentence and no numbers; the CLI rebuilds its two numbers from
//! the deck and the step. That works because both are knowable from outside. A duty is not: it
//! is whatever the controller computed this step. Carrying it through a `BlockReport` would mean
//! a new field on a public struct, which is a breaking change to every caller that builds one.
//!
//! The CLI does not need it carried. It receives every accepted step's block outputs, and a
//! block input is always another block's output: [`Signal::Block`] is this step's value, in the
//! same map the modulator read it from, and [`Signal::BlockPrev`] is the previous accepted
//! step's, which this module keeps for the few signals it watches. So the value checked here is
//! the value the block used, read from the same accepted step, without touching the runtime.
//!
//! # Cost
//!
//! Per accepted step, one map lookup and two comparisons per watched block still unreported,
//! and nothing at all for a deck with no modulator and no table. A block leaves the watch the
//! moment it is reported.

use std::collections::BTreeMap;

use dae_runtime::diagnostic::Diagnostic;
use dae_runtime::{BlockInstance, BlockKind, Signal, SignalValue};

/// What is out of range for one watched block.
enum Range {
    /// A modulator's duty, which it clamps to $[0, 1]$.
    Duty,
    /// A table's input, held at the endpoint outside `[lo, hi]`.
    Table { lo: f64, hi: f64 },
}

struct Watched {
    block: String,
    /// The one input the range applies to: `in=` for a `pwm` or a `table`, the third of
    /// `inputs=` for a `pspwm`.
    input: Signal,
    range: Range,
}

/// Every modulator and table not yet reported, and the previous step's value of any
/// [`Signal::BlockPrev`] one of them reads.
pub struct RangeWatch {
    pending: Vec<Watched>,
    /// Keyed by the block named in a `BlockPrev` input; only those names are kept.
    prev: BTreeMap<String, SignalValue>,
}

impl RangeWatch {
    /// `resumed_prev` is a resumed checkpoint's previous outputs, so that a `BlockPrev` input
    /// reads on the first resumed step what the block itself read; `None` for a fresh run,
    /// where the runtime's own convention is `0` before the first step.
    pub fn new(
        blocks: &[BlockInstance],
        resumed_prev: Option<BTreeMap<String, SignalValue>>,
    ) -> RangeWatch {
        let pending: Vec<Watched> = blocks
            .iter()
            .filter_map(|block| {
                let (index, range) = match &block.kind {
                    BlockKind::Pwm { .. } => (0, Range::Duty),
                    BlockKind::PhaseShiftPwm { .. } => (2, Range::Duty),
                    BlockKind::Table(points) => {
                        let lo = points.first()?.0;
                        let hi = points.last()?.0;
                        (0, Range::Table { lo, hi })
                    }
                    _ => return None,
                };
                Some(Watched {
                    block: block.name.clone(),
                    input: block.inputs.get(index)?.clone(),
                    range,
                })
            })
            .collect();
        let prev = pending
            .iter()
            .filter_map(|w| match &w.input {
                Signal::BlockPrev(name) => Some(name.clone()),
                Signal::Block(_) => None,
            })
            .map(|name| {
                let value = resumed_prev
                    .as_ref()
                    .and_then(|p| p.get(&name).cloned())
                    .unwrap_or(SignalValue::Scalar(0.0));
                (name, value)
            })
            .collect();
        RangeWatch { pending, prev }
    }

    /// The records for every watched block whose input is out of range at the accepted step
    /// `step`, ending at `t`, with `outputs` that step's block outputs. A reported block is not
    /// watched again.
    pub fn check(
        &mut self,
        outputs: &BTreeMap<String, SignalValue>,
        step: usize,
        t: f64,
    ) -> Vec<Diagnostic> {
        let mut found = Vec::new();
        if self.pending.is_empty() {
            return found;
        }
        let prev = &self.prev;
        self.pending.retain(|w| {
            let value = match &w.input {
                Signal::Block(name) => outputs.get(name),
                Signal::BlockPrev(name) => prev.get(name),
            };
            match (value, &w.range) {
                (Some(SignalValue::Scalar(duty)), Range::Duty) => {
                    let bound = if *duty > 1.0 {
                        1.0
                    } else if *duty < 0.0 {
                        0.0
                    } else {
                        return true;
                    };
                    found.push(Diagnostic::duty_out_of_range(
                        &w.block, *duty, bound, step, t,
                    ));
                    false
                }
                (Some(SignalValue::Scalar(x)), Range::Table { lo, hi }) => {
                    match outside(*x, *lo, *hi) {
                        Some(bound) => {
                            found.push(Diagnostic::table_input_out_of_range(
                                &w.block, *x, bound, None, step, t,
                            ));
                            false
                        }
                        None => true,
                    }
                }
                (Some(SignalValue::Vector(xs)), Range::Table { lo, hi }) => {
                    let first = xs
                        .iter()
                        .enumerate()
                        .find_map(|(i, &x)| outside(x, *lo, *hi).map(|bound| (i, x, bound)));
                    match first {
                        Some((i, x, bound)) => {
                            found.push(Diagnostic::table_input_out_of_range(
                                &w.block,
                                x,
                                bound,
                                Some(i),
                                step,
                                t,
                            ));
                            false
                        }
                        None => true,
                    }
                }
                // A vector duty is refused by the runtime before any step; a missing value is
                // the runtime's to report. Neither is this watch's business.
                _ => true,
            }
        });
        found
    }

    /// Keeps this step's value of every `BlockPrev` signal a watched block reads, for the next
    /// step. Nothing to do once the watch is empty.
    pub fn remember(&mut self, outputs: &BTreeMap<String, SignalValue>) {
        if self.pending.is_empty() {
            return;
        }
        for (name, value) in self.prev.iter_mut() {
            if let Some(now) = outputs.get(name) {
                value.clone_from(now);
            }
        }
    }
}

/// The endpoint `x` went past, or `None` when `lo <= x <= hi`. A `NaN` is in range here: it is
/// the finite check's to report, and every comparison against it is false.
fn outside(x: f64, lo: f64, hi: f64) -> Option<f64> {
    if x > hi {
        Some(hi)
    } else if x < lo {
        Some(lo)
    } else {
        None
    }
}
