//! `--progress`: how far a run has got, as records in its event stream (#114).
//!
//! A long run under `--format raw` or `--format samples` writes nothing a caller can read until
//! it ends, so an editor could only show a spinner. The owner's decision: with `--progress`, the
//! run's event stream carries a `record:"progress"` line every half second of wall-clock time,
//! and one more when the run ends. Each line holds the simulated time reached, `t_final` and the
//! number of the step, absolute as every other step number in the stream is (#209):
//!
//! ```json
//! {"record":"progress","time":0.00125,"t_final":0.005,"step":12499}
//! ```
//!
//! The keys `time` and `step` are the ones a diagnostic's `when` uses. Wall-clock rather than a
//! step count, so a stiff run with slow steps is not silent and a fast run is not chatty.
//! Without the flag nothing here runs, and the output is unchanged.
//!
//! Writing a record is best effort. A failed write is dropped, as a diagnostic's is: losing a
//! progress line must not end a run that would otherwise have finished.

use std::time::{Duration, Instant};

/// The wall-clock time between two records, as the owner set it.
pub const INTERVAL: Duration = Duration::from_millis(500);

/// When the next record is due, and the last step seen so the final record can name it.
pub struct Progress {
    t_final: f64,
    next_due: Instant,
    last: Option<(f64, usize)>,
}

impl Progress {
    /// A run that started at `start`: its first record is due [`INTERVAL`] later.
    pub fn new(t_final: f64, start: Instant) -> Progress {
        Progress {
            t_final,
            next_due: start + INTERVAL,
            last: None,
        }
    }

    /// Notes the step numbered `step`, which reached `t`, and returns a record if one is due
    /// at `now`. The next record is then due [`INTERVAL`] after `now`, not after the time this
    /// one was due, so a run stalled in one long step does not owe a burst of records after it.
    pub fn on_step(&mut self, t: f64, step: usize, now: Instant) -> Option<String> {
        self.last = Some((t, step));
        if now < self.next_due {
            return None;
        }
        self.next_due = now + INTERVAL;
        Some(self.line(t, step))
    }

    /// The record for the end of the run: the last step seen, whether or not a record for it
    /// was already written. `None` for a run that took no step at all.
    pub fn finish(&self) -> Option<String> {
        self.last.map(|(t, step)| self.line(t, step))
    }

    fn line(&self, t: f64, step: usize) -> String {
        serde_json::json!({
            "record": "progress",
            "time": t,
            "t_final": self.t_final,
            "step": step,
        })
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> serde_json::Value {
        serde_json::from_str(line).expect("a progress record is JSON")
    }

    #[test]
    fn a_record_every_half_second_of_wall_clock_and_not_per_step() {
        let start = Instant::now();
        let mut p = Progress::new(1e-3, start);
        // A thousand steps inside the first half second: nothing.
        for k in 0..1000 {
            let at = start + Duration::from_micros(k * 400);
            assert!(p.on_step(k as f64 * 1e-7, k as usize, at).is_none());
        }
        let first = p
            .on_step(1e-4, 1000, start + Duration::from_millis(500))
            .expect("due at 0.5 s");
        let r = parsed(&first);
        assert_eq!(r["record"], "progress");
        assert_eq!(r["time"], 1e-4);
        assert_eq!(r["t_final"], 1e-3);
        assert_eq!(r["step"], 1000);
        // The next one is due half a second after that one, not before.
        assert!(p
            .on_step(2e-4, 1001, start + Duration::from_millis(999))
            .is_none());
        assert!(p
            .on_step(3e-4, 1002, start + Duration::from_millis(1000))
            .is_some());
    }

    #[test]
    fn a_long_step_owes_one_record_not_a_burst() {
        let start = Instant::now();
        let mut p = Progress::new(1.0, start);
        assert!(p.on_step(0.5, 1, start + Duration::from_secs(5)).is_some());
        assert!(p
            .on_step(0.6, 2, start + Duration::from_millis(5001))
            .is_none());
    }

    #[test]
    fn the_final_record_names_the_last_step_seen() {
        let start = Instant::now();
        let mut p = Progress::new(2e-3, start);
        assert!(p.finish().is_none(), "no step, no record");
        p.on_step(1e-3, 9, start);
        p.on_step(2e-3, 19, start);
        let r = parsed(&p.finish().unwrap());
        assert_eq!(
            (r["time"].as_f64(), r["step"].as_u64()),
            (Some(2e-3), Some(19))
        );
    }
}
