//! The current through every element that is not an MNA branch (#291): resistors, capacitors,
//! diodes, ideal switches, independent current sources and the two current-output controlled
//! sources (`G`, `F`).
//!
//! None of these is an unknown of the system. A `V`, `L`, `E` or `H` carries its current as a
//! branch variable `I(name)`; every other element's current is a function of the solved
//! unknowns and of the element's own state, and this module evaluates that function after every
//! accepted step. Each current is positive from the element's first terminal to its second,
//! through the element, the same convention a branch current already follows.
//!
//! # Where each current comes from
//!
//! **A linear element's stamp, read back.** For a resistor, a capacitor, a `G`, an `F` and an
//! independent `I`, the current is read off the element's *own* stamp rather than recomputed
//! from its value. Each one is built alone into a one-element system by `general-mna` (with the
//! deck's `.param`s, so a `{RLOAD}` resolves as it does in the run), and the KCL row of its first
//! terminal $p$ is kept. That row says what current leaves $p$ through the element:
//!
//! $$i_e = a_{e,p} \cdot x + \frac{d}{dt}\left(k_{e,p} \cdot x\right) - (B_e u_e)_p$$
//!
//! where $a_{e,p}$ and $k_{e,p}$ are row $p$ of the element's own $A$ and $K$. When $p$ is
//! ground the row of the second terminal $n$ is used with the sign flipped. Reading the stamp
//! back means the value parser, the suffixes and the parameter scoping are `general-mna`'s and
//! nothing here can disagree with them. An `F` is built beside a stand-in for its controlling
//! branch so that the controlling current has a column to land in.
//!
//! **A capacitor's current is the integrator's, not a finite difference.** For an element with
//! a $K$ row the charge is $q = k_{e,p} \cdot x$ (for a capacitor, $q = C(v_p - v_n)$), and its
//! derivative is taken by the formula the step itself used, as [`OperatingPoint::scheme`]
//! records it:
//!
//! $$\text{backward Euler:}\quad i_{n+1} = \frac{q_{n+1} - q_n}{\Delta t}
//! \qquad\qquad
//! \text{trapezoidal:}\quad i_{n+1} = \frac{2\,(q_{n+1} - q_n)}{\Delta t} - i_n$$
//!
//! These are exactly the companion currents the step solved with. A trapezoidal step of this
//! runtime solves $\tfrac{A}{2}(x_n + x_{n+1}) + \tfrac{K}{\Delta t}(x_{n+1} - x_n) =
//! \tfrac{B}{2}(u_n + u_{n+1})$, which is the per-point equation
//! $A x_{n+1} + K \dot x_{n+1} = B u_{n+1}$ with $K\dot x_{n+1} = \tfrac{2K}{\Delta t}(x_{n+1} -
//! x_n) - K\dot x_n$ — the recursion above, element by element. So the reported currents satisfy
//! KCL at every node, at every step, to rounding, and $\sum_n \tfrac{\Delta t}{2}(i_n + i_{n+1})
//! = C\,\Delta v$ holds exactly over any stretch of trapezoidal steps: the charge balance is the
//! integrator's own. A finite difference $C\,\Delta v / \Delta t$ on a trapezoidal step would
//! not be: it is the *average* current over the step, not the current at its end.
//!
//! The trapezoidal recursion needs $i_n$. A fresh run's first step is always backward Euler
//! (see [`crate::simulate_transient`]), which needs none, so every current is anchored from the
//! first row. A run resumed from a checkpoint does not carry the capacitor currents, so until
//! its first backward-Euler step (the next switching event or diode mode change) a capacitor's
//! current is not known and reads `NaN` rather than a plausible wrong number.
//!
//! **A diode's or a switch's current is its active segment's.** A `D` element is stamped as the
//! fixed reference conductance $g_\text{off}$ plus a Norton current that the LCP solves for:
//!
//! $$i = g_\text{off}\, v + \delta_\text{on}\, z_2 - \delta_\text{br}\, z_1$$
//!
//! with $v = v_p - v_n$ and $(z_1, z_2)$ the complementarity variables of the step, which is
//! $g\,(v - v_0)$ of whichever segment is active (`OperatingPoint::diode_raw_ioff` already holds
//! the $z$ terms). An ideal switch gated off is its body diode, so the same expression applies
//! with the body diode's curve; gated on it is the shared $r_\text{on}$, and $i = v / r_\text{on}$.
//! The step's own `diode_names` says which of the two a switch was on that step.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use general_mna::{MnaBuilder, MnaSystem};
use general_spice_core::ast::{ElementInstance, Statement};
use general_spice_core::Dialect;
use pwl_devices::{IdealDiode, IdealSwitch};

use crate::topology::is_ground;
use crate::{DaeError, OperatingPoint, Scheme};

/// The device letters whose current this module reports. Every other letter either is a branch
/// (`V`, `L`, `E`, `H`, whose `I(name)` is already an unknown) or carries no current of its own
/// (`K`, `X`, which is flattened away before this sees it).
pub const REPORTED_LETTERS: [char; 6] = ['R', 'C', 'D', 'G', 'F', 'I'];

/// A node name that cannot appear in a netlist, for the stand-in controlling branch an `F` is
/// built beside.
const STAND_IN_NODE: &str = "__element_current_control__";

/// The currents of every non-branch element of one deck, evaluated step by step.
///
/// Built once per run with [`ElementCurrents::for_netlist`], then handed every accepted step, in
/// order, through [`ElementCurrents::push`]. It holds the previous step's state and each
/// capacitor's previous current, which is why it must see every step and not only the written
/// ones.
pub struct ElementCurrents {
    names: Vec<String>,
    entries: Vec<Entry>,
    /// The previous accepted step's unknowns, in the run's order.
    x_prev: Vec<f64>,
    diode_positions: DiodePositions,
}

/// For each [`Entry::Device`], its position in a step's `diode_names`, kept against the list it
/// was computed from. The list is shared between the steps of one built system, so a pointer
/// comparison says whether it changed, and a step whose list did not change looks nothing up.
#[derive(Default)]
struct DiodePositions {
    names: Option<Arc<[String]>>,
    positions: Vec<Option<usize>>,
}

enum Entry {
    /// An element whose two terminals are both ground: no current can flow through it.
    Grounded,
    Linear(Linear),
    Device(Device),
}

struct Linear {
    /// `+1` when the row is the first terminal's, `-1` when it is the second's.
    sign: f64,
    /// The row of the element's own `A`, as `(index into the run's unknowns, coefficient)`.
    a: Vec<(usize, f64)>,
    /// The row of the element's own `K`, in the same form. Empty for a memoryless element.
    k: Vec<(usize, f64)>,
    source: Option<Source>,
    /// The storage current reported at the previous step, `None` while it is not known.
    storage_prev: Option<f64>,
}

enum Source {
    /// `(B_e u_e)_row`, fixed for the run.
    Constant(f64),
    /// A source whose value moves: a time-varying `I`, or one a `kind=sig2phys` block drives.
    /// Evaluated per step by the element's own one-element system.
    Varying {
        system: Box<MnaSystem>,
        row: usize,
        element: String,
    },
}

struct Device {
    name: String,
    positive: Option<usize>,
    negative: Option<usize>,
    /// The reference slope the LCP fold pins the device's conductance at.
    g_off: f64,
    /// The on-state resistance, for an ideal switch.
    r_on: Option<f64>,
}

impl ElementCurrents {
    /// Prepares the currents of every element of `source` whose letter is in
    /// [`REPORTED_LETTERS`], in netlist order, against a run whose unknowns are `unknowns`.
    ///
    /// `diodes`, `ideal_switches` and `shared_r_on` are the run's own: a `D` element that is an
    /// ideal switch reports its channel current while gated on and its body diode's while off.
    pub fn for_netlist(
        source: &str,
        dialect: Dialect,
        unknowns: &[String],
        diodes: &BTreeMap<String, IdealDiode>,
        ideal_switches: &BTreeMap<String, IdealSwitch>,
        shared_r_on: f64,
    ) -> Result<Self, DaeError> {
        let statements =
            general_mna::parse_and_flatten_typed(source, dialect).map_err(DaeError::Parse)?;
        let index = UnknownLookup::new(unknowns);
        let params: Vec<Statement> = statements
            .iter()
            .filter(|s| matches!(s, Statement::Param(_) | Statement::GlobalParam(_)))
            .cloned()
            .collect();

        let mut names = Vec::new();
        let mut entries = Vec::new();
        for statement in &statements {
            let Statement::ElementInstance(element) = statement else {
                continue;
            };
            if !REPORTED_LETTERS.contains(&element.device_letter) {
                continue;
            }
            let [positive, negative, ..] = element.nodes.as_slice() else {
                continue;
            };
            let entry = if is_ground(positive) && is_ground(negative) {
                Entry::Grounded
            } else if element.device_letter == 'D' {
                let (g_off, r_on) = match ideal_switches.get(&element.name) {
                    Some(switch) => (
                        switch.body_diode_for_drain_source_stamping().g_off,
                        Some(shared_r_on),
                    ),
                    None => (
                        diodes.get(&element.name).map_or(f64::NAN, |d| d.g_off),
                        None,
                    ),
                };
                Entry::Device(Device {
                    name: element.name.clone(),
                    positive: index.node(positive),
                    negative: index.node(negative),
                    g_off,
                    r_on,
                })
            } else {
                Entry::Linear(linear_entry(element, &params, dialect, &index)?)
            };
            names.push(format!("I({})", element.name));
            entries.push(entry);
        }

        let x_prev = initial_state(&statements, dialect, diodes, ideal_switches, &index)
            .unwrap_or_else(|| vec![0.0; unknowns.len()]);
        Ok(ElementCurrents {
            names,
            entries,
            x_prev,
            diode_positions: DiodePositions::default(),
        })
    }

    /// The column names, `I(<element>)`, in the order [`push`](Self::push) writes the values.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Whether any element's value is driven by something that moves during the run, so that
    /// [`push`](Self::push) needs the block outputs. A caller with none to give can skip
    /// building the map.
    pub fn needs_block_outputs(&self) -> bool {
        self.entries.iter().any(|e| {
            matches!(
                e,
                Entry::Linear(Linear {
                    source: Some(Source::Varying { .. }),
                    ..
                })
            )
        })
    }

    /// Each storage element's last reported current, in netlist order, `NaN` for one not
    /// known: what a checkpoint carries as
    /// [`Checkpoint::element_currents`](crate::checkpoint::Checkpoint::element_currents) so that
    /// [`resume_from`](Self::resume_from) can continue the recursion exactly.
    pub fn storage_state(&self) -> Vec<f64> {
        self.storage_entries()
            .map(|linear| linear.storage_prev.unwrap_or(f64::NAN))
            .collect()
    }

    /// Continues from a checkpoint whose last step's unknowns were `x_prev` and whose storage
    /// currents were `storage`, as [`storage_state`](Self::storage_state) wrote them. When
    /// `storage` does not fit this deck (a checkpoint written without them is empty), every
    /// storage current is unknown, and reads `NaN`, until the next backward-Euler step anchors
    /// it again: see the module documentation.
    pub fn resume_from(&mut self, x_prev: &[f64], storage: &[f64]) {
        if x_prev.len() == self.x_prev.len() {
            self.x_prev.copy_from_slice(x_prev);
        }
        let fits = storage.len() == self.storage_entries().count();
        let mut held = storage.iter();
        for entry in &mut self.entries {
            if let Entry::Linear(linear) = entry {
                if linear.k.is_empty() {
                    continue;
                }
                let value = held.next().copied().filter(|_| fits);
                linear.storage_prev = value.filter(|v| v.is_finite());
            }
        }
    }

    fn storage_entries(&self) -> impl Iterator<Item = &Linear> {
        self.entries.iter().filter_map(|e| match e {
            Entry::Linear(linear) if !linear.k.is_empty() => Some(linear),
            _ => None,
        })
    }

    /// Appends the currents at the accepted step `point`, taken at time `t`, to `out`, in
    /// [`names`](Self::names) order, and advances to it. `block_outputs` is the step's scalar
    /// block outputs, read only by a source a `kind=sig2phys` block drives.
    pub fn push(
        &mut self,
        t: f64,
        point: &OperatingPoint,
        block_outputs: &BTreeMap<String, f64>,
        out: &mut Vec<f64>,
    ) {
        let x = &point.x;
        self.refresh_diode_positions(point);
        let positions = &self.diode_positions.positions;
        let mut device = 0;
        for entry in &mut self.entries {
            let current = match entry {
                Entry::Grounded => 0.0,
                Entry::Linear(linear) => {
                    linear.current(t, x, &self.x_prev, point.scheme, block_outputs)
                }
                Entry::Device(d) => {
                    let position = positions.get(device).copied().flatten();
                    device += 1;
                    let v = voltage(x, d.positive) - voltage(x, d.negative);
                    match (position, d.r_on) {
                        (Some(k), _) => d.g_off * v + point.diode_raw_ioff[k],
                        (None, Some(r_on)) => v / r_on,
                        (None, None) => f64::NAN,
                    }
                }
            };
            out.push(current);
        }
        if self.x_prev.len() == x.len() {
            self.x_prev.copy_from_slice(x);
        } else {
            self.x_prev = x.clone();
        }
    }

    /// Recomputes each device entry's position in `point.diode_names` when the list is a
    /// different one from the previous step's.
    fn refresh_diode_positions(&mut self, point: &OperatingPoint) {
        let held = &mut self.diode_positions;
        if held
            .names
            .as_ref()
            .is_some_and(|names| Arc::ptr_eq(names, &point.diode_names))
        {
            return;
        }
        held.positions = self
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Device(d) => Some(point.diode_names.iter().position(|n| *n == d.name)),
                _ => None,
            })
            .collect();
        held.names = Some(Arc::clone(&point.diode_names));
    }
}

impl Linear {
    fn current(
        &mut self,
        t: f64,
        x: &[f64],
        x_prev: &[f64],
        scheme: Scheme,
        block_outputs: &BTreeMap<String, f64>,
    ) -> f64 {
        let dot = |row: &[(usize, f64)], x: &[f64]| -> f64 {
            row.iter()
                .map(|&(j, c)| c * x.get(j).copied().unwrap_or(0.0))
                .sum()
        };
        let mut current = dot(&self.a, x);
        if !self.k.is_empty() {
            let dq = dot(&self.k, x) - dot(&self.k, x_prev);
            let storage = match scheme {
                Scheme::Dc => 0.0,
                Scheme::BackwardEuler { dt } => dq / dt,
                Scheme::Trapezoidal { dt } => match self.storage_prev {
                    Some(previous) => 2.0 * dq / dt - previous,
                    None => f64::NAN,
                },
            };
            self.storage_prev = storage.is_finite().then_some(storage);
            current += storage;
        }
        current -= match &self.source {
            None => 0.0,
            Some(Source::Constant(bu)) => *bu,
            Some(Source::Varying {
                system,
                row,
                element,
            }) => {
                let mut values = block_outputs.clone();
                if let Some(function) = system.transient_sources().get(element) {
                    values.insert(element.clone(), function.value_at(t));
                }
                system
                    .evaluate_u(&values)
                    .map_or(f64::NAN, |u| u.get(*row).copied().unwrap_or(f64::NAN))
            }
        };
        self.sign * current
    }
}

fn voltage(x: &[f64], index: Option<usize>) -> f64 {
    index.map_or(0.0, |i| x[i])
}

/// The run's unknowns by name, case-insensitively, as `general-mna` matches node and element
/// names.
struct UnknownLookup {
    by_name: HashMap<String, usize>,
}

impl UnknownLookup {
    fn new(unknowns: &[String]) -> Self {
        UnknownLookup {
            by_name: unknowns
                .iter()
                .enumerate()
                .map(|(i, name)| (name.to_ascii_uppercase(), i))
                .collect(),
        }
    }

    fn unknown(&self, name: &str) -> Option<usize> {
        self.by_name.get(&name.to_ascii_uppercase()).copied()
    }

    fn node(&self, node: &str) -> Option<usize> {
        if is_ground(node) {
            None
        } else {
            self.unknown(&format!("V({node})"))
        }
    }
}

/// Builds `element` alone (with the deck's `.param`s) and keeps the KCL row of its first
/// non-ground terminal, re-indexed into the run's unknowns.
fn linear_entry(
    element: &ElementInstance,
    params: &[Statement],
    dialect: Dialect,
    index: &UnknownLookup,
) -> Result<Linear, DaeError> {
    let mut statements = params.to_vec();
    statements.push(Statement::ElementInstance(element.clone()));
    if element.device_letter == 'F' {
        // The controlling branch, as a zero-volt source on a node of its own: it gives the
        // controlling current a column named `I(<control>)` and touches no row of the element.
        if let Some(control) = element.raw_params.first() {
            statements.push(Statement::ElementInstance(ElementInstance {
                device_letter: 'V',
                name: control.clone(),
                nodes: vec![STAND_IN_NODE.to_string(), "0".to_string()],
                raw_params: vec!["0".to_string()],
                subckt_name: None,
                span: element.span.clone(),
            }));
        }
    }
    let system = MnaBuilder::new(dialect)
        .build_statements(&statements)
        .map_err(DaeError::Build)?;
    let numeric = system
        .evaluate_structure(&BTreeMap::new())
        .map_err(DaeError::Evaluate)?;
    let own = system.unknowns();
    let node_row = |node: &str| -> Option<usize> {
        let target = format!("V({node})").to_ascii_uppercase();
        own.iter().position(|u| u.to_ascii_uppercase() == target)
    };
    let (row, sign) = match (element.nodes.first(), element.nodes.get(1)) {
        (Some(p), _) if !is_ground(p) => (node_row(p), 1.0),
        (_, Some(n)) => (node_row(n), -1.0),
        _ => (None, 1.0),
    };
    let Some(row) = row else {
        return Ok(Linear {
            sign,
            a: Vec::new(),
            k: Vec::new(),
            source: None,
            storage_prev: None,
        });
    };
    let reindex = |matrix: &general_mna::Matrix<f64>| -> Vec<(usize, f64)> {
        (0..own.len())
            .filter_map(|j| {
                let c = matrix[(row, j)];
                (c != 0.0)
                    .then(|| index.unknown(&own[j]).map(|full| (full, c)))
                    .flatten()
            })
            .collect()
    };
    let bu = numeric.u.get(row).copied().unwrap_or(0.0);
    let source = if bu == 0.0 {
        None
    } else if bu.is_finite() {
        Some(Source::Constant(bu))
    } else {
        Some(Source::Varying {
            system: Box::new(system.clone()),
            row,
            element: element.name.clone(),
        })
    };
    Ok(Linear {
        sign,
        a: reindex(&numeric.a),
        k: reindex(&numeric.k),
        source,
        storage_prev: None,
    })
}

/// The state a fresh run starts from, in the run's unknown order: the netlist's `ic=` and `.IC`
/// assignments, every other unknown at rest. `None` when the deck declares none (the run starts
/// from rest) or when they do not resolve here, in which case the run itself has already
/// refused them.
fn initial_state(
    statements: &[Statement],
    dialect: Dialect,
    diodes: &BTreeMap<String, IdealDiode>,
    ideal_switches: &BTreeMap<String, IdealSwitch>,
    index: &UnknownLookup,
) -> Option<Vec<f64>> {
    let declares = statements.iter().any(|s| match s {
        Statement::Ic(..) => true,
        Statement::ElementInstance(e) => e.raw_params.iter().any(|p| {
            p.split_once('=')
                .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("ic"))
        }),
        _ => false,
    });
    if !declares {
        return None;
    }
    let system = MnaBuilder::new(dialect).build_statements(statements).ok()?;
    let mut all_diodes = diodes.clone();
    for (name, switch) in ideal_switches {
        all_diodes.insert(name.clone(), switch.body_diode_for_drain_source_stamping());
    }
    let x0 = crate::resolve_initial_state(&system, &all_diodes, None).ok()?;
    let mut x = vec![0.0; index.by_name.len()];
    for (name, value) in system.unknowns().iter().zip(x0) {
        if let Some(i) = index.unknown(name) {
            x[i] = value;
        }
    }
    Some(x)
}
