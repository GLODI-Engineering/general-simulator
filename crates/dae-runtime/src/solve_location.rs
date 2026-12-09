//! Where in a run a solve-stage failure happened: the step, the instant, and the switch
//! configuration the solver was working in when it gave up.
//!
//! # Why this exists
//!
//! A solver failure used to carry nothing but its own kind. `SingularMatrix` knew a pivot
//! column, `LcpError` was a fieldless enum, and neither knew a time, a step or which devices
//! were conducting — so the L4 record for the failure that matters most, a converter that stops
//! solving at one switching instant, omitted `when` entirely and the user was told only that
//! their circuit was broken (general-simulator#187, the companion to #188 which built the
//! record).
//!
//! The difference this makes is the difference between *"your circuit is broken"* and *"at
//! t = 5.000000e-4 s, step 4999, `DSW1` and `DSW2` were conducting"*.
//!
//! # What is known, and how well
//!
//! The two halves of a configuration are **not** equally certain, and this module keeps them
//! apart rather than averaging them into one list:
//!
//! * A gate command is **exogenous and exact for the failing step**. The build this step was
//!   solved against stamped a closed switch as its on-resistance, so [`DeviceState::GatedOn`]
//!   is a fact about the system that failed.
//! * A diode's segment — including the body diode standing in for a gated-off switch — is
//!   whatever the **previous accepted step** resolved it into. At the moment of failure this
//!   step's own segments do not exist: resolving them is precisely what failed. The previous
//!   step's classification is the configuration this step started from, and it is also the
//!   active set the warm start offered the complementarity solver, so it is the right thing to
//!   report — provided a reader is told that is what it is.
//!
//! A device whose state is unknown — the first step of a run has no previous segments, and a
//! gate edge rebuilds the device set — is **omitted**, never guessed. That is rule 3 of the L4
//! contract, applied one device at a time.

use std::collections::BTreeMap;

use crate::{GateState, Segment};
use pwl_devices::IdealDiode;

/// What one piecewise-linear device was doing in the configuration that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    /// An ideal switch whose channel the failing build closed, on this step's own gate command.
    /// Exact, and the usual diagnosis: two of these across one voltage source is a short.
    GatedOn,
    /// A device the previous accepted step resolved into a conducting segment — forward, or
    /// breakdown. A hypothesis about this step, and the one the solver started from.
    Conducting,
    /// A device the previous accepted step resolved into its blocking (leakage) segment.
    Blocking,
}

impl DeviceState {
    /// Whether this device was carrying current. Breakdown counts: a diode in avalanche is
    /// conducting, in the direction a reader will not expect, which is exactly why it is worth
    /// seeing in a failure.
    pub fn is_conducting(self) -> bool {
        matches!(self, DeviceState::GatedOn | DeviceState::Conducting)
    }
}

/// Which piecewise-linear devices were conducting and which were blocking when a step failed.
///
/// Ordered by element name (a `BTreeMap`'s own order), so two records of the same failure read
/// the same way and a diff between two runs is a diff about the circuit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwitchConfiguration {
    devices: BTreeMap<String, DeviceState>,
}

impl SwitchConfiguration {
    /// The configuration of a step solved with no piecewise-linear device in a known state.
    ///
    /// Not the same claim as "nothing was conducting": an empty configuration serialises to no
    /// fields at all, which says this producer does not know, while an empty `conducting` list
    /// beside a non-empty configuration says it looked.
    pub fn unknown() -> SwitchConfiguration {
        SwitchConfiguration::default()
    }

    /// The configuration a step was solved in, from the three things a step knows about its own
    /// devices.
    ///
    /// * `gates` — each ideal switch's command at this step, as the build used it.
    /// * `diodes` — every device folded into the complementarity problem, keyed by element name,
    ///   including the body diodes standing in for gated-off switches.
    /// * `segments` — which segment each of those was in at the previous accepted step, in the
    ///   *previous* step's own device order. `None` on the first step of a run.
    /// * `previous_devices` — the previous step's resolved current per device name. Read for its
    ///   **keys** only, which are the names `segments` is positional against.
    ///
    /// A gate command wins over a segment for the same name: a gated-on switch is not in the
    /// complementarity problem at all, so a segment carrying its name would be a stale reading
    /// from before the gate closed.
    ///
    /// # Why the previous device names have to be checked
    ///
    /// `segments` is a `Vec` in the order of the map it was classified from, and a gate edge
    /// rebuilds that map: a switch gating off adds its body diode to the fold and one gating on
    /// removes it. Zipping this step's names against the previous step's segments is therefore
    /// only valid while the device set has not moved — and comparing lengths alone is not
    /// enough, because one switch closing as another opens leaves the count unchanged and the
    /// names different. A diagnostic that reports the wrong element is worse than one that
    /// reports less, so the names are compared and the segments are dropped entirely unless
    /// they match.
    pub(crate) fn of(
        gates: &BTreeMap<String, GateState>,
        diodes: &BTreeMap<String, IdealDiode>,
        segments: &Option<Vec<Segment>>,
        previous_devices: &BTreeMap<String, f64>,
    ) -> SwitchConfiguration {
        let mut devices = BTreeMap::new();
        let same_devices =
            previous_devices.len() == diodes.len() && previous_devices.keys().eq(diodes.keys());
        if let Some(segments) = segments
            .as_ref()
            .filter(|s| s.len() == diodes.len() && same_devices)
        {
            for (name, segment) in diodes.keys().zip(segments) {
                let state = match segment {
                    Segment::Forward | Segment::Breakdown => DeviceState::Conducting,
                    Segment::Leakage => DeviceState::Blocking,
                };
                devices.insert(name.clone(), state);
            }
        }
        for (name, gate) in gates {
            if *gate == GateState::On {
                devices.insert(name.clone(), DeviceState::GatedOn);
            }
        }
        SwitchConfiguration { devices }
    }

    /// True when no device's state is known, so a record omits the lists entirely.
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// Every device and its state, by element name.
    pub fn devices(&self) -> impl Iterator<Item = (&str, DeviceState)> {
        self.devices.iter().map(|(name, state)| (&**name, *state))
    }

    /// The names that were carrying current — the list the headline of a diagnostic reads.
    pub fn conducting(&self) -> Vec<&str> {
        self.names(|state| state.is_conducting())
    }

    /// The names that were blocking.
    pub fn blocking(&self) -> Vec<&str> {
        self.names(|state| state == DeviceState::Blocking)
    }

    /// The subset of [`Self::conducting`] whose conduction is a gate command at this step rather
    /// than a segment the previous step resolved. Reported separately because the two are known
    /// to different standards — see this module's own doc comment.
    pub fn gated_on(&self) -> Vec<&str> {
        self.names(|state| state == DeviceState::GatedOn)
    }

    fn names(&self, keep: impl Fn(DeviceState) -> bool) -> Vec<&str> {
        self.devices
            .iter()
            .filter(|(_, state)| keep(**state))
            .map(|(name, _)| &**name)
            .collect()
    }
}

/// The step a solve-stage failure happened on, and the configuration it happened in.
///
/// Attached to a failure by [`crate::DaeError::at_step`], read by
/// [`crate::diagnostic::Diagnostic::from_dae_error`] into the L4 record's `when` and the switch
/// fields.
#[derive(Debug, Clone, PartialEq)]
pub struct SolveLocation {
    /// The run's own step counter, from zero — the same number the checkpoint stores and the
    /// adaptive controller counts, so a user reading both sees one index.
    pub step: usize,
    /// The solver time this step was being solved at, in seconds. For an adaptive run it is the
    /// instant of the attempt that failed, which is the one that is not in the output, rather
    /// than the end of the last accepted step.
    pub time: f64,
    /// Which devices were conducting and which were blocking. Possibly
    /// [`SwitchConfiguration::unknown`] — see [`SolveLocation::at`].
    pub switches: SwitchConfiguration,
}

impl SolveLocation {
    /// The step and the instant alone, for a failure raised where the switch configuration is
    /// not yet known.
    ///
    /// The case this exists for is a block's own failure: the block graph is evaluated *before*
    /// the gates are resolved from its outputs, so a C, Python or Octave block that throws at a
    /// step fails at a moment when this step's configuration is the thing that has not been
    /// computed. The instant is still worth every bit of its weight, and inventing the rest
    /// would be the fabricated default rule 3 forbids.
    pub fn at(step: usize, time: f64) -> SolveLocation {
        SolveLocation {
            step,
            time,
            switches: SwitchConfiguration::unknown(),
        }
    }

    /// The step, the instant and the configuration the circuit was being solved in.
    pub fn in_configuration(
        step: usize,
        time: f64,
        switches: SwitchConfiguration,
    ) -> SolveLocation {
        SolveLocation {
            step,
            time,
            switches,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diode() -> IdealDiode {
        IdealDiode::new(0.0, -1e4, 0.0, 0.7, 1.0)
    }

    fn gates(pairs: &[(&str, GateState)]) -> BTreeMap<String, GateState> {
        pairs
            .iter()
            .map(|(name, state)| (name.to_string(), *state))
            .collect()
    }

    fn diodes(names: &[&str]) -> BTreeMap<String, IdealDiode> {
        names
            .iter()
            .map(|name| (name.to_string(), diode()))
            .collect()
    }

    /// The previous step's resolved currents, whose keys are the device set `segments` was
    /// classified against. Only the keys are read.
    fn previously(names: &[&str]) -> BTreeMap<String, f64> {
        names.iter().map(|name| (name.to_string(), 0.0)).collect()
    }

    #[test]
    fn a_gate_command_is_known_exactly_and_a_segment_is_the_previous_step() {
        let configuration = SwitchConfiguration::of(
            &gates(&[("DSW1", GateState::On), ("DSW2", GateState::Off)]),
            &diodes(&["D3", "DSW2"]),
            &Some(vec![Segment::Forward, Segment::Leakage]),
            &previously(&["D3", "DSW2"]),
        );
        assert_eq!(configuration.conducting(), vec!["D3", "DSW1"]);
        assert_eq!(configuration.blocking(), vec!["DSW2"]);
        assert_eq!(
            configuration.gated_on(),
            vec!["DSW1"],
            "only the gate command is a fact about the failing step itself"
        );
    }

    #[test]
    fn a_device_with_no_previous_segment_is_absent_rather_than_assumed_to_be_blocking() {
        // The first step of a run: the gates are known, the diodes are not.
        let configuration = SwitchConfiguration::of(
            &gates(&[("DSW1", GateState::On)]),
            &diodes(&["D1", "D2"]),
            &None,
            &previously(&[]),
        );
        assert_eq!(configuration.conducting(), vec!["DSW1"]);
        assert!(
            configuration.blocking().is_empty(),
            "D1 and D2 would be a guess: {configuration:?}"
        );
        assert_eq!(configuration.devices().count(), 1);
    }

    #[test]
    fn a_classification_of_another_device_set_is_not_reported_against_these_names() {
        // What a gate edge leaves behind: a gated-off switch's body diode left the fold, so the
        // previous step's segment list is one device longer than this step's.
        let configuration = SwitchConfiguration::of(
            &gates(&[("DSW1", GateState::On)]),
            &diodes(&["D1"]),
            &Some(vec![Segment::Forward, Segment::Leakage]),
            &previously(&["D1", "DSW2"]),
        );
        assert_eq!(configuration.conducting(), vec!["DSW1"]);
        assert!(configuration.blocking().is_empty(), "{configuration:?}");
    }

    #[test]
    fn a_gate_command_overrides_a_stale_segment_for_the_same_switch() {
        // `DSW1` was blocking as a body diode last step and is gated on now. Reporting it as
        // blocking would name the one device the user has to look at as the innocent one.
        let configuration = SwitchConfiguration::of(
            &gates(&[("DSW1", GateState::On)]),
            &diodes(&["DSW1"]),
            &Some(vec![Segment::Leakage]),
            &previously(&["DSW1"]),
        );
        assert_eq!(configuration.conducting(), vec!["DSW1"]);
        assert!(configuration.blocking().is_empty(), "{configuration:?}");
    }

    #[test]
    fn one_switch_closing_as_another_opens_keeps_the_count_and_changes_the_names() {
        // The case a length check alone would get wrong, and the reason the previous step's
        // device names are compared: `DSW2` would otherwise be reported in `DSW1`'s segment,
        // naming the wrong element in a diagnostic whose whole job is to name the right one.
        let configuration = SwitchConfiguration::of(
            &gates(&[("DSW1", GateState::On), ("DSW2", GateState::Off)]),
            &diodes(&["D3", "DSW2"]),
            &Some(vec![Segment::Leakage, Segment::Forward]),
            &previously(&["D3", "DSW1"]),
        );
        assert_eq!(configuration.conducting(), vec!["DSW1"]);
        assert!(
            configuration.blocking().is_empty(),
            "the segments were classified against another device set: {configuration:?}"
        );
    }

    #[test]
    fn nothing_known_is_not_the_same_as_nothing_conducting() {
        assert!(SwitchConfiguration::unknown().is_empty());
        let nothing_conducts = SwitchConfiguration::of(
            &BTreeMap::new(),
            &diodes(&["D1"]),
            &Some(vec![Segment::Leakage]),
            &previously(&["D1"]),
        );
        assert!(
            !nothing_conducts.is_empty(),
            "this one looked and found D1 blocking"
        );
        assert!(nothing_conducts.conducting().is_empty());
    }
}
