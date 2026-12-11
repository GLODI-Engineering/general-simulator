//! Extracts each `D` element's two terminal node names from an already-parsed (and, per
//! `general-mna`'s `hierarchy::flatten`, already hierarchy-resolved) statement list.
//! `general-mna` parses this same information internally
//! (`general_spice_core::ast::ElementInstance::nodes`) but doesn't expose per-device topology in
//! its public API (only the resulting unknown/input names) — this crate needs the raw node
//! names to know which two MNA unknowns a diode's voltage is the difference of. Operating on the
//! caller's own already-parsed `statements` (rather than re-parsing raw text here) is what keeps
//! this in sync with whatever `MnaSystem` the caller built from that same statement list — in
//! particular, a diode declared inside a `.subckt` body only exists under its flattened,
//! dotted-path name (e.g. `X1.D1`), which a fresh from-scratch text re-parse would never see.

use std::collections::BTreeMap;
use std::sync::Arc;

use general_spice_core::ast::Statement;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiodeNodes {
    pub positive: String,
    pub negative: String,
}

pub fn diode_nodes(statements: &[Statement]) -> BTreeMap<String, DiodeNodes> {
    let mut result = BTreeMap::new();
    for statement in statements {
        let Statement::ElementInstance(element) = statement else {
            continue;
        };
        if element.device_letter != 'D' {
            continue;
        }
        if let [positive, negative, ..] = element.nodes.as_slice() {
            result.insert(
                element.name.clone(),
                DiodeNodes {
                    positive: positive.clone(),
                    negative: negative.clone(),
                },
            );
        }
    }
    result
}

pub fn is_ground(node: &str) -> bool {
    node == "0" || node.eq_ignore_ascii_case("gnd")
}

/// Finds `node`'s index among `unknowns` (which store node unknowns as `"V(<name>)"`),
/// matching case-insensitively the same way `general-mna` itself normalizes node names.
/// `None` for a ground node, matching `general-mna`'s own convention of never allocating an
/// unknown for ground.
pub fn node_index(unknowns: &[String], node: &str) -> Option<usize> {
    if is_ground(node) {
        return None;
    }
    let target = node.to_ascii_uppercase();
    unknowns.iter().position(|unknown| {
        unknown
            .strip_prefix("V(")
            .and_then(|rest| rest.strip_suffix(')'))
            .map(|inner| inner.to_ascii_uppercase())
            == Some(target.clone())
    })
}

/// Everything one piecewise-linear device contributes to a fold that the *netlist* decides:
/// which input column carries its Norton current, which two unknowns its terminal voltage is the
/// difference of, and what it is called.
///
/// None of it can move between steps. The unknown order, the input order and each device's two
/// terminals are fixed when the system is built, so a fold that re-derives them is asking the
/// same question of the same strings on every step of the run (#179).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIndices {
    /// The device's element name, as both the `diodes` map and the netlist spell it.
    pub name: String,
    /// Its column in `system.inputs`, i.e. which column of `B` its Norton current stamps
    /// through.
    pub input_column: usize,
    /// Its positive terminal's index among `system.unknowns`, `None` for ground.
    pub positive: Option<usize>,
    /// Its negative terminal's index among `system.unknowns`, `None` for ground.
    pub negative: Option<usize>,
}

/// A device in the `diodes` map with no matching column in the built system's inputs. Carries
/// the element name so the caller can report *which* device, which is the only thing a reader
/// of the error can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownDiodeInput(pub String);

/// The [`DeviceIndices`] of one built system, derived on first use and then kept while the
/// system they describe is still the one being folded.
///
/// # Why this is validated rather than assumed
///
/// The table is positions *into* `system.unknowns` and `system.inputs`, in the `diodes` map's
/// own key order. All three are fixed for a built system, so holding the table beside the
/// system's other derived work ([`crate::linsolve::SystemCaches`]) is right — but "beside" is
/// a convention, and a stale index is not an error anyone sees: it would read some other
/// unknown's voltage as a device's terminal and report plausible numbers for a device nobody
/// drew. [`crate::simulate_closed_loop_run`] once held one `SystemCaches` across a system it
/// rebuilt on every step (fixed in #190), which is exactly that hazard, and it is how this
/// validation came to be written rather than assumed.
///
/// So the key is what the table was derived from: the unknown order, the input order and the
/// device names. The comparison is `order + inputs + d` string equalities per fold against the
/// `d` × `order` case-folding scans and the whole rebuilt `diode_nodes` map it replaces — the
/// same trade [`crate::linsolve::FactorCache`] makes, and for the same reason. A system that is
/// not the one the table came from simply misses and rebuilds.
///
/// # Why it is built lazily
///
/// The one piece of the derivation that can *fail* — a device with no input column — is a
/// condition the fold already reports as [`crate::DaeError::UnknownDiodeInput`]. Deriving the
/// table on the fold that needs it keeps that error on the path that already returns it, so no
/// caller gains a new failure mode and [`crate::linsolve::SystemCaches::for_system`] stays
/// infallible and single-argument.
#[derive(Default)]
pub struct DeviceTable {
    held: Option<Held>,
}

/// A table and the unknown order, input order and device names it was derived from.
struct Held {
    /// Shared, not copied, into every [`crate::OperatingPoint`] a fold against this system
    /// returns (#192).
    unknowns: Arc<[String]>,
    inputs: Vec<String>,
    entries: Vec<DeviceIndices>,
    /// The entries' names, in their order, shared into every operating point the same way.
    names: Arc<[String]>,
}

/// What [`DeviceTable::get_or_build`] hands the fold: the indices, and the two name lists an
/// [`crate::OperatingPoint`] reports, held once per system rather than allocated per fold
/// (#192).
pub struct Devices<'a> {
    /// Each device's indices, in `diodes` iteration order.
    pub entries: &'a [DeviceIndices],
    /// The system's unknowns.
    pub unknowns: &'a Arc<[String]>,
    /// `entries`' names, in the same order.
    pub names: &'a Arc<[String]>,
}

impl Held {
    /// Whether this was derived from exactly this system and this device set. The device names
    /// are compared against [`DeviceIndices::name`] rather than against a second copy of them,
    /// so there is no list that can drift out of step with the entries.
    fn describes(
        &self,
        system: &general_mna::MnaSystem,
        diodes: &BTreeMap<String, pwl_devices::IdealDiode>,
    ) -> bool {
        *self.unknowns == *system.unknowns()
            && self.inputs == system.inputs()
            && self.entries.len() == diodes.len()
            && self
                .entries
                .iter()
                .map(|entry| &entry.name)
                .eq(diodes.keys())
    }
}

impl DeviceTable {
    /// The table for `system` and `diodes`, built from `statements` on the first call and on
    /// any call where the held one describes something else.
    ///
    /// The entries are in `diodes` iteration order — a `BTreeMap`, so alphabetical by name —
    /// which is the order the fold walks its devices in and the order
    /// [`crate::OperatingPoint::diode_names`] reports.
    pub fn get_or_build(
        &mut self,
        system: &general_mna::MnaSystem,
        statements: &[Statement],
        diodes: &BTreeMap<String, pwl_devices::IdealDiode>,
    ) -> Result<Devices<'_>, UnknownDiodeInput> {
        if !self
            .held
            .as_ref()
            .is_some_and(|held| held.describes(system, diodes))
        {
            let entries = build_device_indices(system, statements, diodes)?;
            self.held = Some(Held {
                unknowns: system.unknowns().into(),
                inputs: system.inputs().to_vec(),
                names: entries.iter().map(|entry| entry.name.clone()).collect(),
                entries,
            });
        }
        let held = self
            .held
            .as_ref()
            .expect("the table was just built or already described this system");
        Ok(Devices {
            entries: &held.entries,
            unknowns: &held.unknowns,
            names: &held.names,
        })
    }
}

/// Resolves every device's indices once. The `diode_nodes` map is built here and dropped here:
/// before #179 the fold rebuilt that whole `BTreeMap` on every fold — twice per adaptive
/// attempt — to read `d` entries out of it.
fn build_device_indices(
    system: &general_mna::MnaSystem,
    statements: &[Statement],
    diodes: &BTreeMap<String, pwl_devices::IdealDiode>,
) -> Result<Vec<DeviceIndices>, UnknownDiodeInput> {
    let nodes = diode_nodes(statements);
    let mut entries = Vec::with_capacity(diodes.len());
    for name in diodes.keys() {
        // The input column first, then the terminals: the same order the fold asked in, so a
        // device that is both missing a column and missing from `nodes` still reports the
        // error rather than panicking on the lookup.
        let input_column = system
            .inputs()
            .iter()
            .position(|input| input == name)
            .ok_or_else(|| UnknownDiodeInput(name.clone()))?;
        let terminals = &nodes[name];
        entries.push(DeviceIndices {
            name: name.clone(),
            input_column,
            positive: node_index(system.unknowns(), &terminals.positive),
            negative: node_index(system.unknowns(), &terminals.negative),
        });
    }
    Ok(entries)
}
