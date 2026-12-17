//! `kind=measure` netlist statements: ngspice `.measure`/Xyce `.MEASURE`-style post-processing
//! measurements over a **completed** transient trace.
//!
//! # Why this lives here, not in `general-mna`/`dae-runtime`
//!
//! A measurement (`MAX`, `RMS`, `TRIG`/`TARG`, `FOUR`, ...) is evaluated exactly once, after a
//! simulation finishes, over the full resolved waveform — it has no bearing on circuit topology
//! or per-step block evaluation, so it does not belong in `general-mna`'s `BlockKind`/block
//! graph (`dae-runtime` never sees it). See `book/dev-guide/src/measurements.md` for the full
//! architecture rationale. This module recognizes and strips `kind=measure` lines from the
//! netlist text *before* it reaches `general_mna::build_system` (see [`extract`]), so
//! `general-mna` never has to know `measure` is a `kind=` value at all — no changes to
//! `general-mna` or `spice-lsp` were needed for this feature.
//!
//! The actual measurement math (Δt-weighted scalar reductions, straddling-sample threshold
//! crossings, exact per-segment analytic Fourier analysis, error norms) is not reimplemented
//! here — every measurement in this module is a thin field-parsing/dispatch layer over the
//! `gs-waveform-measurements` crate; see that crate's own `src/lib.rs` doc comment for the
//! numerical techniques and why they matter for a variable-timestep trace.

use std::collections::BTreeMap;

use general_spice_core::ast::{BlockInstance as AstBlockInstance, Statement};
use general_spice_core::Dialect;
use gs_waveform_measurements::{
    avg, deriv_at, deriv_when, err1, error_norm, find_at, find_when, four, freq, integ,
    interpolate, max, min, off_time, on_time, peak_to_peak, resolve_event, rms, when, Edge,
    EventSpec, MeasureError, Norm, Occurrence, Sample, Threshold, Window,
};

/// One parsed `kind=measure` line: a name (its own block name in the netlist) plus what to
/// compute. Resolved lazily against the completed trace by [`evaluate_all`].
pub struct MeasureSpec {
    pub name: String,
    pub line: usize,
    pub kind: MeasureKind,
}

/// Which side of a `WHEN`/`TRIG`/`TARG` threshold clause is given: a fixed level (`*_val=`) or
/// another signal (`*_ref=`) — ngspice/Xyce's `WHEN <var>=<value>` vs. `WHEN <var>=<variable2>`.
pub enum ThresholdCfg {
    Value(f64),
    Ref(String),
}

/// Which occurrence of which edge direction to accept — ngspice/Xyce's `RISE=`/`FALL=`/`CROSS=`
/// qualifiers, `n` (1-based) or `LAST`.
pub struct CrossingCfg {
    pub edge: Edge,
    pub occurrence: Occurrence,
}

/// The trigger/target event specification shared by `TRIG`/`TARG` clauses in a `trig_targ`
/// measurement — an owned counterpart to `gs_waveform_measurements::EventSpec` that names its
/// signal(s) by string instead of borrowing `Sample` slices, since those aren't available until
/// the trace is resolved.
pub enum EventCfg {
    At(f64),
    Crossing {
        var: String,
        threshold: ThresholdCfg,
        window: Window,
        crossing: CrossingCfg,
    },
    FracMax {
        var: String,
        frac: f64,
        window: Window,
        crossing: CrossingCfg,
    },
}

/// The specific measurement to compute — one variant per `type=` value, see
/// `book/user-guide/src/measurements.md` for the full field reference of each.
pub enum MeasureKind {
    Max {
        out: String,
        window: Window,
    },
    Min {
        out: String,
        window: Window,
    },
    MaxAt {
        out: String,
        window: Window,
    },
    MinAt {
        out: String,
        window: Window,
    },
    Pp {
        out: String,
        window: Window,
    },
    Avg {
        out: String,
        window: Window,
    },
    Rms {
        out: String,
        window: Window,
    },
    Integ {
        out: String,
        window: Window,
    },
    DerivAt {
        out: String,
        at: f64,
    },
    DerivWhen {
        out: String,
        when_var: String,
        threshold: ThresholdCfg,
        window: Window,
        crossing: CrossingCfg,
    },
    FindAt {
        out: String,
        at: f64,
    },
    FindWhen {
        out: String,
        when_var: String,
        threshold: ThresholdCfg,
        window: Window,
        crossing: CrossingCfg,
    },
    When {
        out: String,
        threshold: ThresholdCfg,
        window: Window,
        crossing: CrossingCfg,
    },
    TrigTarg {
        trig: EventCfg,
        targ: EventCfg,
    },
    Freq {
        out: String,
        on: f64,
        off: f64,
        window: Window,
    },
    OnTime {
        out: String,
        on: f64,
        off: f64,
        window: Window,
    },
    OffTime {
        out: String,
        on: f64,
        off: f64,
        window: Window,
    },
    Four {
        out: String,
        fundamental: f64,
        harmonics: usize,
        window: Window,
    },
    Err1 {
        out: String,
        reference: String,
        minval: f64,
        ymin: f64,
        ymax: f64,
        window: Window,
    },
    Err2 {
        out: String,
        reference: String,
        minval: f64,
        ymin: f64,
        ymax: f64,
        window: Window,
    },
    Error {
        out: String,
        reference: String,
        norm: Norm,
        window: Window,
    },
    /// $\eta = \overline{p_{out}} / \overline{p_{in}}$ over one window (#271): the ratio of two
    /// averages, the same quantity the `type=efficiency` rule bounds, as a number in the log.
    Efficiency {
        input: String,
        output: String,
        window: Window,
    },
}

/// Every signal name (a CSV/raw column, keyed by `out=`/`*_ref=`/`trig_var=`/`targ_var=`/etc.)
/// that `specs` will need at evaluation time — used by the CLI's streaming writer to know which
/// columns to keep a full `(t, value)` history for while every other column streams straight to
/// disk without ever being held in memory (see `evaluate_one`'s own use of `samples_of`, which
/// only ever looks up columns by name — a "shadow" waveform containing just these names plus
/// `"t"` works identically to the real, full one). Matches every `MeasureKind`/`EventCfg`/
/// `ThresholdCfg` variant explicitly (no wildcard arm) so adding a new variant with its own
/// signal-name field is a compile error here until this function accounts for it too.
pub fn referenced_signals(specs: &[MeasureSpec]) -> std::collections::BTreeSet<String> {
    fn threshold(t: &ThresholdCfg, out: &mut std::collections::BTreeSet<String>) {
        if let ThresholdCfg::Ref(name) = t {
            out.insert(name.clone());
        }
    }
    fn event_cfg(e: &EventCfg, out: &mut std::collections::BTreeSet<String>) {
        match e {
            EventCfg::At(_) => {}
            EventCfg::Crossing {
                var, threshold: th, ..
            } => {
                out.insert(var.clone());
                threshold(th, out);
            }
            EventCfg::FracMax { var, .. } => {
                out.insert(var.clone());
            }
        }
    }

    let mut out = std::collections::BTreeSet::new();
    for spec in specs {
        match &spec.kind {
            MeasureKind::Max { out: o, .. }
            | MeasureKind::Min { out: o, .. }
            | MeasureKind::MaxAt { out: o, .. }
            | MeasureKind::MinAt { out: o, .. }
            | MeasureKind::Pp { out: o, .. }
            | MeasureKind::Avg { out: o, .. }
            | MeasureKind::Rms { out: o, .. }
            | MeasureKind::Integ { out: o, .. }
            | MeasureKind::DerivAt { out: o, .. }
            | MeasureKind::FindAt { out: o, .. }
            | MeasureKind::Freq { out: o, .. }
            | MeasureKind::OnTime { out: o, .. }
            | MeasureKind::OffTime { out: o, .. }
            | MeasureKind::Four { out: o, .. } => {
                out.insert(o.clone());
            }
            MeasureKind::DerivWhen {
                out: o,
                when_var,
                threshold: th,
                ..
            }
            | MeasureKind::FindWhen {
                out: o,
                when_var,
                threshold: th,
                ..
            } => {
                out.insert(o.clone());
                out.insert(when_var.clone());
                threshold(th, &mut out);
            }
            MeasureKind::When {
                out: o,
                threshold: th,
                ..
            } => {
                out.insert(o.clone());
                threshold(th, &mut out);
            }
            MeasureKind::TrigTarg { trig, targ } => {
                event_cfg(trig, &mut out);
                event_cfg(targ, &mut out);
            }
            MeasureKind::Err1 {
                out: o, reference, ..
            }
            | MeasureKind::Err2 {
                out: o, reference, ..
            }
            | MeasureKind::Error {
                out: o, reference, ..
            } => {
                out.insert(o.clone());
                out.insert(reference.clone());
            }
            MeasureKind::Efficiency { input, output, .. } => {
                out.insert(input.clone());
                out.insert(output.clone());
            }
        }
    }
    // A leading minus reads a column negated (see `samples_of`), so the column kept is the one
    // without it.
    out.into_iter()
        .map(|name| match name.strip_prefix('-') {
            Some(column) => column.to_string(),
            None => name,
        })
        .collect()
}

/// The waveform columns a declared port's power is computed from: the voltage of each of its
/// nodes that is not ground, and its branch current (#271).
pub fn port_columns(port: &crate::rules::Port) -> Vec<String> {
    let mut columns = Vec::with_capacity(3);
    for node in [&port.positive, &port.negative] {
        if node != "0" {
            columns.push(format!("V({node})"));
        }
    }
    columns.push(format!("I({})", port.branch));
    columns
}

/// [`referenced_signals`], with every name that is a declared port replaced by the columns its
/// power is computed from ([`port_columns`]), so the streaming writer keeps those.
pub fn referenced_columns(
    specs: &[MeasureSpec],
    ports: &BTreeMap<String, crate::rules::Port>,
) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    for name in referenced_signals(specs) {
        match ports.get(&name) {
            Some(port) => out.extend(port_columns(port)),
            None => {
                out.insert(name);
            }
        }
    }
    out
}

/// Appends a column for every declared port some measurement names and the waveform does not
/// already carry under that name (#271): its instantaneous power,
/// $p = V(\text{positive}, \text{negative}) \times I(\text{branch})$, negated when `i=` carried
/// the minus -- the same product the rules engine reads, sample by sample.
///
/// A port whose columns are not all in the waveform gets no column, so the measurement naming
/// it fails with the ordinary unknown-signal error rather than with a power made from part of
/// the product.
pub fn add_port_columns(
    specs: &[MeasureSpec],
    ports: &BTreeMap<String, crate::rules::Port>,
    headers: &mut Vec<String>,
    rows: &mut [Vec<f64>],
) {
    for name in referenced_signals(specs) {
        let Some(port) = ports.get(&name) else {
            continue;
        };
        if headers.contains(&name) {
            continue;
        }
        let index = |column: String| headers.iter().position(|h| *h == column);
        let node = |n: &str| -> Option<Option<usize>> {
            if n == "0" {
                Some(None)
            } else {
                index(format!("V({n})")).map(Some)
            }
        };
        let (Some(positive), Some(negative), Some(current)) = (
            node(&port.positive),
            node(&port.negative),
            index(format!("I({})", port.branch)),
        ) else {
            continue;
        };
        let sign = if port.negate { -1.0 } else { 1.0 };
        for row in rows.iter_mut() {
            let v = positive.map_or(0.0, |i| row[i]) - negative.map_or(0.0, |i| row[i]);
            let power = v * sign * row[current];
            row.push(power);
        }
        headers.push(name);
    }
}

/// Scans `source` for `kind=measure` `BlockInstance` lines, returning `(source with those exact
/// lines blanked out, the parsed measurement specs)`. Blanking (not deleting) preserves every
/// other statement's own line span, so re-parsing the returned text for `general_mna::
/// build_system` reports diagnostics at the same line numbers a user sees in their editor.
///
/// `general_mna::build_system` never sees `kind=measure` at all — its own `kind=` dispatch has
/// no entry for `"measure"` and would reject it as an unknown device kind (see
/// `general-mna/src/system_builder.rs`'s final `other => Err(...)` arm), which is exactly why
/// this filtering has to happen before that call, not after.
///
/// The error is typed so that a syntax error keeps its line as a number (#194); a refused
/// `kind=measure` card is a sentence with no line.
pub fn extract(
    source: &str,
    dialect: Dialect,
) -> Result<(String, Vec<MeasureSpec>), general_mna::NetlistError> {
    let statements = general_mna::parse_and_flatten_typed(source, dialect)?;
    let mut specs = Vec::new();
    let mut blank_lines: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();

    for stmt in &statements {
        let Statement::BlockInstance(bi) = stmt else {
            continue;
        };
        let fields: BTreeMap<&str, &str> = bi
            .fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        if fields.get("kind").copied() != Some("measure") {
            continue;
        }
        specs.push(parse_measure_spec(bi, &fields)?);
        for line in bi.span.clone() {
            blank_lines.insert(line);
        }
    }

    if blank_lines.is_empty() {
        return Ok((source.to_string(), specs));
    }
    let mut out = String::with_capacity(source.len());
    for (i, line) in source.lines().enumerate() {
        let line_no = i + 1;
        if !blank_lines.contains(&line_no) {
            out.push_str(line);
        }
        out.push('\n');
    }
    Ok((out, specs))
}

fn parse_measure_spec(
    bi: &AstBlockInstance,
    fields: &BTreeMap<&str, &str>,
) -> Result<MeasureSpec, String> {
    let name = bi.name.clone();
    let line = bi.span.start;
    let ctx = |msg: String| -> String { format!("line {line}: measurement '{name}': {msg}") };

    let mtype = get_str(fields, "type").map_err(ctx)?;
    let out = get_str(fields, "out");

    let kind = match mtype.as_str() {
        "max" => MeasureKind::Max {
            out: out.map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        "min" => MeasureKind::Min {
            out: out.map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        "max_at" => MeasureKind::MaxAt {
            out: out.map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        "min_at" => MeasureKind::MinAt {
            out: out.map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        "pp" => MeasureKind::Pp {
            out: out.map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        "avg" => MeasureKind::Avg {
            out: out.map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        "rms" => MeasureKind::Rms {
            out: out.map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        "integ" => MeasureKind::Integ {
            out: out.map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        "deriv" => {
            let o = out.map_err(ctx)?;
            if let Some(at) = get_f64_opt(fields, "at").map_err(ctx)? {
                MeasureKind::DerivAt { out: o, at }
            } else {
                MeasureKind::DerivWhen {
                    out: o,
                    when_var: get_str(fields, "when").map_err(ctx)?,
                    threshold: threshold(fields, "when_").map_err(ctx)?,
                    window: window(fields, "").map_err(ctx)?,
                    crossing: crossing(fields, "").map_err(ctx)?,
                }
            }
        }
        "find" => {
            let o = out.map_err(ctx)?;
            if let Some(at) = get_f64_opt(fields, "at").map_err(ctx)? {
                MeasureKind::FindAt { out: o, at }
            } else {
                MeasureKind::FindWhen {
                    out: o,
                    when_var: get_str(fields, "when").map_err(ctx)?,
                    threshold: threshold(fields, "when_").map_err(ctx)?,
                    window: window(fields, "").map_err(ctx)?,
                    crossing: crossing(fields, "").map_err(ctx)?,
                }
            }
        }
        "when" => MeasureKind::When {
            out: out.map_err(ctx)?,
            threshold: threshold(fields, "when_").map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
            crossing: crossing(fields, "").map_err(ctx)?,
        },
        "trig_targ" => MeasureKind::TrigTarg {
            trig: event_cfg(fields, "trig_").map_err(ctx)?,
            targ: event_cfg(fields, "targ_").map_err(ctx)?,
        },
        "freq" => MeasureKind::Freq {
            out: out.map_err(ctx)?,
            on: get_f64(fields, "on").map_err(ctx)?,
            off: get_f64(fields, "off").map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        "on_time" => MeasureKind::OnTime {
            out: out.map_err(ctx)?,
            on: get_f64(fields, "on").map_err(ctx)?,
            off: get_f64(fields, "off").map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        "off_time" => MeasureKind::OffTime {
            out: out.map_err(ctx)?,
            on: get_f64(fields, "on").map_err(ctx)?,
            off: get_f64(fields, "off").map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        "four" => MeasureKind::Four {
            out: out.map_err(ctx)?,
            fundamental: get_f64(fields, "fundamental").map_err(ctx)?,
            harmonics: get_f64(fields, "harmonics").map_err(ctx)? as usize,
            window: window(fields, "").map_err(ctx)?,
        },
        "err1" => MeasureKind::Err1 {
            out: out.map_err(ctx)?,
            reference: get_str(fields, "ref").map_err(ctx)?,
            minval: get_f64_opt(fields, "minval").map_err(ctx)?.unwrap_or(1e-12),
            ymin: get_f64_opt(fields, "ymin").map_err(ctx)?.unwrap_or(0.0),
            ymax: get_f64_opt(fields, "ymax")
                .map_err(ctx)?
                .unwrap_or(f64::INFINITY),
            window: window(fields, "").map_err(ctx)?,
        },
        "err2" => MeasureKind::Err2 {
            out: out.map_err(ctx)?,
            reference: get_str(fields, "ref").map_err(ctx)?,
            minval: get_f64_opt(fields, "minval").map_err(ctx)?.unwrap_or(1e-12),
            ymin: get_f64_opt(fields, "ymin").map_err(ctx)?.unwrap_or(0.0),
            ymax: get_f64_opt(fields, "ymax")
                .map_err(ctx)?
                .unwrap_or(f64::INFINITY),
            window: window(fields, "").map_err(ctx)?,
        },
        "error" => {
            let norm = match fields.get("norm").copied() {
                Some("l1") => Norm::L1,
                Some("l2") | None => Norm::L2,
                Some("infnorm") => Norm::InfNorm,
                Some(other) => {
                    return Err(ctx(format!(
                        "unknown 'norm' value '{other}' (expected l1, l2, or infnorm)"
                    )))
                }
            };
            MeasureKind::Error {
                out: out.map_err(ctx)?,
                reference: get_str(fields, "ref").map_err(ctx)?,
                norm,
                window: window(fields, "").map_err(ctx)?,
            }
        }
        "efficiency" => MeasureKind::Efficiency {
            input: get_str(fields, "in").map_err(ctx)?,
            output: get_str(fields, "out").map_err(ctx)?,
            window: window(fields, "").map_err(ctx)?,
        },
        other => {
            return Err(ctx(format!(
                "unknown measurement 'type' value '{other}' (expected one of: max, min, max_at, \
                 min_at, pp, avg, rms, integ, deriv, find, when, trig_targ, freq, on_time, \
                 off_time, four, err1, err2, error, efficiency)"
            )))
        }
    };

    Ok(MeasureSpec { name, line, kind })
}

fn event_cfg(fields: &BTreeMap<&str, &str>, prefix: &str) -> Result<EventCfg, String> {
    if let Some(at) = get_f64_opt(fields, &format!("{prefix}at"))? {
        return Ok(EventCfg::At(at));
    }
    let var = get_str(fields, &format!("{prefix}var"))?;
    let win = window(fields, prefix)?;
    if let Some(frac) = get_f64_opt(fields, &format!("{prefix}frac_max"))? {
        return Ok(EventCfg::FracMax {
            var,
            frac,
            window: win,
            crossing: crossing(fields, prefix)?,
        });
    }
    Ok(EventCfg::Crossing {
        var,
        threshold: threshold(fields, prefix)?,
        window: win,
        crossing: crossing(fields, prefix)?,
    })
}

fn window(fields: &BTreeMap<&str, &str>, prefix: &str) -> Result<Window, String> {
    Ok(Window {
        from: get_f64_opt(fields, &format!("{prefix}from"))?,
        to: get_f64_opt(fields, &format!("{prefix}to"))?,
        td: get_f64_opt(fields, &format!("{prefix}td"))?,
    })
}

fn threshold(fields: &BTreeMap<&str, &str>, prefix: &str) -> Result<ThresholdCfg, String> {
    let val_key = format!("{prefix}val");
    let ref_key = format!("{prefix}ref");
    match (fields.get(val_key.as_str()), fields.get(ref_key.as_str())) {
        (Some(v), None) => Ok(ThresholdCfg::Value(
            crate::rules::parse_number(v).ok_or_else(|| format!("'{val_key}' is not a number"))?,
        )),
        (None, Some(r)) => Ok(ThresholdCfg::Ref(r.to_string())),
        (Some(_), Some(_)) => Err(format!(
            "'{val_key}' and '{ref_key}' are mutually exclusive"
        )),
        (None, None) => Err(format!("missing '{val_key}' or '{ref_key}'")),
    }
}

fn crossing(fields: &BTreeMap<&str, &str>, prefix: &str) -> Result<CrossingCfg, String> {
    let rise = fields.get(format!("{prefix}rise").as_str()).copied();
    let fall = fields.get(format!("{prefix}fall").as_str()).copied();
    let cross = fields.get(format!("{prefix}cross").as_str()).copied();
    let (edge, raw) = match (rise, fall, cross) {
        (Some(v), None, None) => (Edge::Rising, v),
        (None, Some(v), None) => (Edge::Falling, v),
        (None, None, Some(v)) => (Edge::Either, v),
        (None, None, None) => (Edge::Rising, "1"),
        _ => {
            return Err(format!(
                "'{prefix}rise'/'{prefix}fall'/'{prefix}cross' are mutually exclusive"
            ))
        }
    };
    let occurrence = if raw.eq_ignore_ascii_case("last") {
        Occurrence::Last
    } else {
        let n: usize = raw.parse().map_err(|_| {
            format!(
                "'{prefix}rise'/'{prefix}fall'/'{prefix}cross' value must be a positive integer \
                 or 'last', got '{raw}'"
            )
        })?;
        Occurrence::Nth(n)
    };
    Ok(CrossingCfg { edge, occurrence })
}

fn get_str(fields: &BTreeMap<&str, &str>, key: &str) -> Result<String, String> {
    fields
        .get(key)
        .map(|s| s.to_string())
        .ok_or_else(|| format!("missing field '{key}'"))
}

fn get_f64(fields: &BTreeMap<&str, &str>, key: &str) -> Result<f64, String> {
    let raw = get_str(fields, key)?;
    crate::rules::parse_number(&raw).ok_or_else(|| format!("field '{key}' is not a number"))
}

fn get_f64_opt(fields: &BTreeMap<&str, &str>, key: &str) -> Result<Option<f64>, String> {
    match fields.get(key) {
        Some(v) => Ok(Some(
            crate::rules::parse_number(v)
                .ok_or_else(|| format!("field '{key}' is not a number"))?,
        )),
        None => Ok(None),
    }
}

/// Extracts every real (`t`, `value`) sample of `name` from the resolved waveform. `name` must
/// match a header exactly — `V(<node>)` for a node voltage, `I(<element>)` for an element's
/// current (a branch the solver solves for, or one of the element currents #291 added), a
/// declared block's own name (or `<name>[<i>]` for a vector-valued block output) otherwise, the
/// same convention the CSV/raw output already uses.
///
/// A leading minus, `-P(VIN)`, reads the column negated (#271), the way a port's `i=-VIN` does.
/// An element power follows the passive sign convention, so a source delivering power reads
/// negative, and `-P(VIN)` is the power it delivers.
fn samples_of(headers: &[String], rows: &[Vec<f64>], name: &str) -> Result<Vec<Sample>, String> {
    let (column, sign) = match name.strip_prefix('-') {
        Some(column) => (column, -1.0),
        None => (name, 1.0),
    };
    let idx = headers.iter().position(|h| h == column).ok_or_else(|| {
        format!(
            "unknown signal '{column}' (not a column of the resolved waveform — expected \
             'V(<node>)' for a node voltage, 'I(<element>)' for an element's current, \
             'P(<element>)' for the power it absorbs, or a declared block's own name)"
        )
    })?;
    Ok(rows
        .iter()
        .map(|r| Sample::new(r[0], sign * r[idx]))
        .collect())
}

/// The samples of `samples` inside `window` (`from=`/`td=` to `to=`, both ends inclusive), for
/// the measurements that compare samples one by one rather than integrate (#303): `err1`,
/// `err2` and `error` used to accept `from=`/`to=` and read the whole run anyway.
fn in_window(samples: Vec<Sample>, window: &Window) -> Vec<Sample> {
    let lo = match (window.from, window.td) {
        (Some(a), Some(b)) => a.max(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => f64::NEG_INFINITY,
    };
    let hi = window.to.unwrap_or(f64::INFINITY);
    samples
        .into_iter()
        .filter(|s| s.t >= lo && s.t <= hi)
        .collect()
}

/// Xyce's `ERR2`: the mean of the per-sample relative difference's magnitude,
///
/// $$\mathrm{ERR2} = \frac{1}{N}\sum_{i=1}^{N}
/// \left|\frac{M_i - C_i}{\max(\mathrm{minval}, |M_i|)}\right|$$
///
/// with `comparison` interpolated onto `measured`'s sample times and a sample skipped when
/// $|M_i|$ is outside `[ymin, ymax]`. Computed here rather than by
/// `gs_waveform_measurements::err2`, which sums the signed terms (#303, gs-waveform-measurements#9): a lag that leads half
/// the time and trails the other half cancelled itself, and a term near a zero crossing of the
/// measured signal, divided by `minval`, decided the sign of the whole result. Xyce takes the
/// absolute value of each term (`fabs` in its `MeasureErr2`), so the result is never negative.
fn err2(
    measured: &[Sample],
    comparison: &[Sample],
    minval: f64,
    ymin: f64,
    ymax: f64,
) -> gs_waveform_measurements::Result<f64> {
    if measured.is_empty() || comparison.is_empty() {
        return Err(MeasureError::EmptySeries);
    }
    let terms: Vec<f64> = measured
        .iter()
        .filter(|m| m.v.abs() >= ymin && m.v.abs() <= ymax)
        .filter_map(|m| {
            let c = interpolate(comparison, m.t)?;
            Some(((m.v - c) / minval.max(m.v.abs())).abs())
        })
        .collect();
    if terms.is_empty() {
        return Err(MeasureError::EmptyWindow);
    }
    Ok(terms.iter().sum::<f64>() / terms.len() as f64)
}

fn resolve_event_cfg(cfg: &EventCfg, headers: &[String], rows: &[Vec<f64>]) -> Result<f64, String> {
    match cfg {
        EventCfg::At(t) => Ok(*t),
        EventCfg::Crossing {
            var,
            threshold,
            window,
            crossing,
        } => {
            let samples = samples_of(headers, rows, var)?;
            let thr_samples;
            let thr = match threshold {
                ThresholdCfg::Value(v) => Threshold::Value(*v),
                ThresholdCfg::Ref(r) => {
                    thr_samples = samples_of(headers, rows, r)?;
                    Threshold::Variable(&thr_samples)
                }
            };
            let spec = EventSpec::Crossing {
                var: &samples,
                threshold: thr,
                window: *window,
                edge: crossing.edge,
                occurrence: crossing.occurrence,
            };
            resolve_event(&spec).map_err(|e| e.to_string())
        }
        EventCfg::FracMax {
            var,
            frac,
            window,
            crossing,
        } => {
            let samples = samples_of(headers, rows, var)?;
            let spec = EventSpec::FracMax {
                var: &samples,
                frac: *frac,
                window: *window,
                edge: crossing.edge,
                occurrence: crossing.occurrence,
            };
            resolve_event(&spec).map_err(|e| e.to_string())
        }
    }
}

/// One measurement's outcome: its own `name` (redundant with the key inside `Ok`'s labels for
/// the common single-result case, but always present so a failed measurement can still be
/// reported by name) paired with either its `(label, value)` results or an error message.
type MeasureOutcome = (String, Result<Vec<(String, f64)>, String>);

/// Evaluates every collected measurement against the completed `(headers, rows)` waveform
/// (`headers[0]` is always `"t"`, exactly as built for CSV/raw output), returning one or more
/// `(label, value)` results per spec — most measurement types produce exactly one, `four`
/// produces one per harmonic plus (when at least 3 harmonics were requested) a THD line. A
/// failure on one measurement (an unknown signal name, an out-of-window crossing that never
/// occurs, ...) does not abort the others — each spec's own `Result` is reported independently.
pub fn evaluate_all(
    specs: &[MeasureSpec],
    headers: &[String],
    rows: &[Vec<f64>],
) -> Vec<MeasureOutcome> {
    specs
        .iter()
        .map(|spec| (spec.name.clone(), evaluate_one(spec, headers, rows)))
        .collect()
}

fn evaluate_one(
    spec: &MeasureSpec,
    headers: &[String],
    rows: &[Vec<f64>],
) -> Result<Vec<(String, f64)>, String> {
    let name = &spec.name;
    let wrap = |e: gs_waveform_measurements::MeasureError| -> String {
        format!("line {}: measurement '{name}': {e}", spec.line)
    };
    let result = match &spec.kind {
        MeasureKind::Max { out, window } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), max(&s, window).map_err(wrap)?.value)]
        }
        MeasureKind::Min { out, window } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), min(&s, window).map_err(wrap)?.value)]
        }
        MeasureKind::MaxAt { out, window } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), max(&s, window).map_err(wrap)?.time)]
        }
        MeasureKind::MinAt { out, window } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), min(&s, window).map_err(wrap)?.time)]
        }
        MeasureKind::Pp { out, window } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), peak_to_peak(&s, window).map_err(wrap)?)]
        }
        MeasureKind::Avg { out, window } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), avg(&s, window).map_err(wrap)?)]
        }
        MeasureKind::Efficiency {
            input,
            output,
            window,
        } => {
            let p_in = avg(&samples_of(headers, rows, input)?, window).map_err(wrap)?;
            let p_out = avg(&samples_of(headers, rows, output)?, window).map_err(wrap)?;
            if p_in == 0.0 || !p_in.is_finite() {
                return Err(format!(
                    "line {}: measurement '{name}': the average of '{input}' over the window is \
                     {p_in}, so there is no ratio to report",
                    spec.line
                ));
            }
            vec![(name.clone(), p_out / p_in)]
        }
        MeasureKind::Rms { out, window } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), rms(&s, window).map_err(wrap)?)]
        }
        MeasureKind::Integ { out, window } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), integ(&s, window).map_err(wrap)?)]
        }
        MeasureKind::DerivAt { out, at } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), deriv_at(&s, *at).map_err(wrap)?)]
        }
        MeasureKind::DerivWhen {
            out,
            when_var,
            threshold,
            window,
            crossing,
        } => {
            let variable = samples_of(headers, rows, out)?;
            let when_samples = samples_of(headers, rows, when_var)?;
            let thr_samples;
            let thr = match threshold {
                ThresholdCfg::Value(v) => Threshold::Value(*v),
                ThresholdCfg::Ref(r) => {
                    thr_samples = samples_of(headers, rows, r)?;
                    Threshold::Variable(&thr_samples)
                }
            };
            let v = deriv_when(
                &variable,
                &when_samples,
                thr,
                window,
                crossing.edge,
                crossing.occurrence,
            )
            .map_err(wrap)?;
            vec![(name.clone(), v)]
        }
        MeasureKind::FindAt { out, at } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), find_at(&s, *at).map_err(wrap)?)]
        }
        MeasureKind::FindWhen {
            out,
            when_var,
            threshold,
            window,
            crossing,
        } => {
            let find_var = samples_of(headers, rows, out)?;
            let when_samples = samples_of(headers, rows, when_var)?;
            let thr_samples;
            let thr = match threshold {
                ThresholdCfg::Value(v) => Threshold::Value(*v),
                ThresholdCfg::Ref(r) => {
                    thr_samples = samples_of(headers, rows, r)?;
                    Threshold::Variable(&thr_samples)
                }
            };
            let v = find_when(
                &find_var,
                &when_samples,
                thr,
                window,
                crossing.edge,
                crossing.occurrence,
            )
            .map_err(wrap)?;
            vec![(name.clone(), v)]
        }
        MeasureKind::When {
            out,
            threshold,
            window,
            crossing,
        } => {
            let var_samples = samples_of(headers, rows, out)?;
            let thr_samples;
            let thr = match threshold {
                ThresholdCfg::Value(v) => Threshold::Value(*v),
                ThresholdCfg::Ref(r) => {
                    thr_samples = samples_of(headers, rows, r)?;
                    Threshold::Variable(&thr_samples)
                }
            };
            let t = when(
                &var_samples,
                thr,
                window,
                crossing.edge,
                crossing.occurrence,
            )
            .map_err(wrap)?;
            vec![(name.clone(), t)]
        }
        MeasureKind::TrigTarg { trig, targ } => {
            let t_trig = resolve_event_cfg(trig, headers, rows)
                .map_err(|e| format!("line {}: measurement '{name}': trig: {e}", spec.line))?;
            let t_targ = resolve_event_cfg(targ, headers, rows)
                .map_err(|e| format!("line {}: measurement '{name}': targ: {e}", spec.line))?;
            vec![(name.clone(), t_targ - t_trig)]
        }
        MeasureKind::Freq {
            out,
            on,
            off,
            window,
        } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), freq(&s, window, *on, *off).map_err(wrap)?)]
        }
        MeasureKind::OnTime {
            out,
            on,
            off,
            window,
        } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), on_time(&s, window, *on, *off).map_err(wrap)?)]
        }
        MeasureKind::OffTime {
            out,
            on,
            off,
            window,
        } => {
            let s = samples_of(headers, rows, out)?;
            vec![(name.clone(), off_time(&s, window, *on, *off).map_err(wrap)?)]
        }
        MeasureKind::Four {
            out,
            fundamental,
            harmonics,
            window,
        } => {
            let s = samples_of(headers, rows, out)?;
            let result = four(&s, window, *fundamental, *harmonics).map_err(wrap)?;
            let mut out_vals = Vec::new();
            for h in &result.harmonics {
                if h.order == 0 {
                    out_vals.push((format!("{name}_dc"), h.magnitude));
                } else {
                    out_vals.push((format!("{name}_h{}_mag", h.order), h.magnitude));
                    out_vals.push((format!("{name}_h{}_phase_deg", h.order), h.phase_degrees));
                }
            }
            if *harmonics >= 3 {
                out_vals.push((format!("{name}_thd_percent"), result.thd_percent));
            }
            out_vals
        }
        MeasureKind::Err1 {
            out,
            reference,
            minval,
            ymin,
            ymax,
            window,
        } => {
            let measured = in_window(samples_of(headers, rows, out)?, window);
            let comparison = samples_of(headers, rows, reference)?;
            let v = err1(&measured, &comparison, *minval, *ymin, *ymax).map_err(wrap)?;
            vec![(name.clone(), v)]
        }
        MeasureKind::Err2 {
            out,
            reference,
            minval,
            ymin,
            ymax,
            window,
        } => {
            let measured = in_window(samples_of(headers, rows, out)?, window);
            let comparison = samples_of(headers, rows, reference)?;
            let v = err2(&measured, &comparison, *minval, *ymin, *ymax).map_err(wrap)?;
            vec![(name.clone(), v)]
        }
        MeasureKind::Error {
            out,
            reference,
            norm,
            window,
        } => {
            let measured = in_window(samples_of(headers, rows, out)?, window);
            let reference_samples = samples_of(headers, rows, reference)?;
            let v = error_norm(&measured, &reference_samples, *norm).map_err(wrap)?;
            vec![(name.clone(), v)]
        }
    };
    Ok(result)
}

#[cfg(test)]
mod field_grammar_tests {
    use super::{extract, MeasureKind, MeasureSpec};
    use general_spice_core::dialect::Dialect;

    /// `(from, to)` of whichever kind this spec is, as plain numbers.
    fn window_of(spec: &MeasureSpec) -> (Option<f64>, Option<f64>) {
        match &spec.kind {
            MeasureKind::Rms { window, .. } => (window.from, window.to),
            _ => panic!("expected an Rms measurement for {}", spec.name),
        }
    }

    /// A `kind=measure` field takes the same SPICE suffixes every other field takes.
    ///
    /// general-simulator#57. `from=200u` used to fail with `field 'from' is not a number`,
    /// measured against the built binary, because this module parsed its fields with a plain
    /// `f64::parse` while `kind=rule` -- the other thing this CLI parses itself -- went through
    /// the suffix grammar. A window written in microseconds is the natural way to write one.
    #[test]
    fn a_measure_window_takes_suffixes() {
        let suffixed = "V1 1 0 5\nR1 1 0 1k\nS kind=phys2sig node=1\n                        M kind=measure type=rms out=S from=200u to=500u\n";
        let plain = "V1 1 0 5\nR1 1 0 1000\nS kind=phys2sig node=1\n                     M kind=measure type=rms out=S from=200e-6 to=500e-6\n";

        let (_, from_suffixed) = extract(suffixed, Dialect::Ngspice).expect("suffixed");
        let (_, from_plain) = extract(plain, Dialect::Ngspice).expect("plain");

        assert_eq!(from_suffixed.len(), 1);
        // Bit-identical, not merely close: the parser appends the suffix as an exponent rather
        // than multiplying, so `200u` and `200e-6` are one value.
        assert_eq!(window_of(&from_suffixed[0]), window_of(&from_plain[0]));
        assert_eq!(window_of(&from_suffixed[0]), (Some(200e-6), Some(500e-6)));
    }

    /// `M` is milli here too, as it is everywhere else in the grammar.
    #[test]
    fn a_measure_field_reads_m_as_milli() {
        let source = "V1 1 0 5\nR1 1 0 1k\nS kind=phys2sig node=1\n                      M kind=measure type=rms out=S from=1m to=2m\n";
        let (_, specs) = extract(source, Dialect::Ngspice).expect("parses");
        assert_eq!(window_of(&specs[0]), (Some(1e-3), Some(2e-3)));
    }

    /// A field that is not a number in any grammar still says so, by name.
    #[test]
    fn a_measure_field_that_is_not_a_number_is_still_refused() {
        let source = "V1 1 0 5\nR1 1 0 1k\nS kind=phys2sig node=1\n                      M kind=measure type=rms out=S from=soon\n";
        let err = match extract(source, Dialect::Ngspice) {
            Err(message) => message.to_string(),
            Ok(_) => panic!("'from=soon' should not parse"),
        };
        assert!(err.contains("'from' is not a number"), "{err}");
    }
}

#[cfg(test)]
mod negated_name_tests {
    use super::{extract, referenced_signals, samples_of};
    use general_spice_core::dialect::Dialect;

    /// A leading minus reads the column negated (#271), so a source's delivered power is
    /// `-P(VIN)`, and the column kept for it is `P(VIN)`.
    #[test]
    fn a_leading_minus_reads_the_column_negated() {
        let headers = vec!["t".to_string(), "P(VIN)".to_string()];
        let rows = vec![vec![0.0, -2.0], vec![1.0, -4.0]];
        let negated = samples_of(&headers, &rows, "-P(VIN)").expect("resolves");
        assert_eq!(
            negated.iter().map(|s| s.v).collect::<Vec<_>>(),
            vec![2.0, 4.0]
        );
        let err = samples_of(&headers, &rows, "-P(R9)").unwrap_err();
        assert!(err.contains("unknown signal 'P(R9)'"), "{err}");

        let source = "V1 1 0 5\nR1 1 0 1k\n\
                      ETA kind=measure type=efficiency in=-P(V1) out=P(R1) from=0 to=1\n";
        let (_, specs) = extract(source, Dialect::Ngspice).expect("parses");
        let names: Vec<String> = referenced_signals(&specs).into_iter().collect();
        assert_eq!(names, vec!["P(R1)".to_string(), "P(V1)".to_string()]);
    }
}

#[cfg(test)]
mod comparison_tests {
    use super::{err2, in_window, Sample, Window};

    /// #303: each term's magnitude is averaged, so a lead and a lag do not cancel and the
    /// result is never negative.
    #[test]
    fn err2_averages_magnitudes() {
        let m = [Sample::new(0.0, 1.0), Sample::new(1.0, -1.0)];
        let c = [Sample::new(0.0, 1.5), Sample::new(1.0, -0.5)];
        // Terms: (1 - 1.5)/1 = -0.5 and (-1 + 0.5)/1 = -0.5 -> 0.5; a signed mean is -0.5.
        assert_eq!(err2(&m, &c, 1e-12, 0.0, f64::INFINITY).unwrap(), 0.5);
        // A lead and a lag: terms +0.5 and -0.5. A signed mean would report 0.
        let c = [Sample::new(0.0, 0.5), Sample::new(1.0, -0.5)];
        assert_eq!(err2(&m, &c, 1e-12, 0.0, f64::INFINITY).unwrap(), 0.5);
    }

    #[test]
    fn a_window_keeps_the_samples_inside_it() {
        let s: Vec<Sample> = (0..5).map(|i| Sample::new(i as f64, i as f64)).collect();
        let w = Window {
            from: Some(1.0),
            to: Some(3.0),
            td: Some(2.0),
        };
        let kept: Vec<f64> = in_window(s.clone(), &w).iter().map(|x| x.t).collect();
        assert_eq!(kept, vec![2.0, 3.0]);
        assert_eq!(in_window(s, &Window::FULL).len(), 5);
    }
}
