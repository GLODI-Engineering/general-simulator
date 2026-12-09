---
id: GOTCHA-007
discovered: 2026-12-09
discovered_by: contributor
scope:
  - crates/dae-runtime/src/**
  - crates/general-simulator-cli/**
severity: high
status: documented
reproducibility: full
tags: [ideal-switch, pivoting, non-finite, mna]
---

# GOTCHA-007 — `r_on = 0` stamps an infinite conductance, and whether you are told depends on the topology

## Symptom

A truly *ideal* switch — `r_on = 0` on a `kind=ideal_switch` card — gives one of two completely
different outcomes for the same mistake, decided by where the switch sits:

| Deck | Outcome |
|---|---|
| Two zero-ohm switches **in parallel** across `V1`, both gated on | `DaeError::Linear` — a singular matrix, reported and located |
| Two zero-ohm switches **in series** across `V1`, both gated on | **`Ok`**, with every unknown `NaN` |

The second is the dangerous one: `--mode transient` exits `0` and writes a `NaN` column to the
CSV. Nothing in L1, L2 or L4 says the run went wrong.

## Reproduction

```rust
let switch = IdealSwitch::new(0.0, IdealDiode::new(0.0, -1e4, 0.0, 0.7, 1.0));
// Parallel: refused.
//   V1 a 0 5 / DSW1 a 0 sw / DSW2 a 0 sw
//   -> Err(Linear(SingularMatrix { pivot_column: 1 }))
// Series: accepted, and wrong.
//   V1 a 0 5 / DSW1 a b sw / DSW2 b 0 sw
//   -> Ok, x = [NaN, NaN, NaN] for ["V(a)", "V(b)", "I(V1)"]
```

Both through `solve_dc_with_ideal_switches(netlist, Dialect::Ngspice, &BTreeMap::new(),
&switches, 0.0)`, and both the same through a transient run.

## Root cause

`general-mna` stamps a closed switch as the admittance `1/R_on` — `Expression::reciprocal` of
the shared on-resistance. At $R_{on} = 0$ that is $+\infty$, so the matrix handed to the
factorisation carries an infinite entry rather than an ill-conditioned one.

What the elimination then does depends on where the infinity lands:

- **Parallel.** The infinity lands on one node's diagonal, with the source's constraint row
  finite. Eliminating that column divides a finite entry by $\infty$, which is exactly $0$, so
  the remaining pivot is an exact zero and `general_mna::factor` reports
  `Singular { column: 1 }` — observed, and the engine's own sentence for it already names the
  cause: *a shorted voltage source*.
- **Series.** The infinity appears in two rows with opposite signs, so the elimination computes
  $\infty - \infty = \text{NaN}$. The pivot search is `max_by(total_cmp)` on magnitudes, and
  `f64::total_cmp` ranks `NaN` **above** infinity, so the `NaN` is chosen as the pivot. The
  singularity test is `pivot.abs() <= tolerance`, and every comparison against `NaN` is false —
  so a `NaN` pivot passes as a good one. The factorisation completes, every substitution
  returns `NaN`, and no pivot was ever zero, so nothing was reported as singular.

So the two cases differ in floating-point arithmetic, not in physics. Both decks are the same
modelling error.

## Fix or workaround

Give an ideal switch a small but finite on-resistance — $R_{on} = 10^{-6}\,\Omega$ rather than
$0$ — unless the deck is *deliberately* probing the singular case. The series deck above then
solves, with a very large current, which is the physically honest answer to shorting a source.

`r_on = 0` is still useful on purpose: `crates/dae-runtime/tests/a_solver_failure_says_where.rs`
uses the parallel form precisely because it is the one deliberate singular circuit in the suite.

## Prevention

A check for a non-finite solved state, raised as a located failure like every other, is
[#199](https://github.com/GLODI-Engineering/general-simulator/issues/199). Until it exists, the
`NaN` half of this gotcha has no gate at all — which is why it is recorded here rather than left
in a pull request's prose.

## References

- `crates/dae-runtime/tests/a_solver_failure_says_where.rs` — the parallel deck, as the fixture
  for a located singular-matrix diagnostic.
- `general-mna`'s `builder.rs`, the `SwitchState::On` arm: `stamp_admittance(...,
  resistance.reciprocal())`.
- general-simulator#187 (a solve failure says where) and #199 (the missing non-finite check).

## History

- 2026-12-09: Discovered while building the deliberately singular circuit for #187's test, by
  comparing four candidate decks for one that fails *reportably*.
