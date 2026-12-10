---
id: GOTCHA-007
discovered: 2026-12-09
discovered_by: contributor
scope:
  - crates/dae-runtime/src/**
  - crates/general-simulator-cli/**
severity: high
status: fixed
reproducibility: full
tags: [ideal-switch, pivoting, non-finite, mna]
---

# GOTCHA-007 — `r_on = 0` stamps an infinite conductance, and whether you are told depended on the topology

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

`r_on = 0` is no longer a way to build a deliberately *singular* circuit: since #220 it fails as
`non-finite-matrix` in both topologies (see Prevention). `crates/dae-runtime/tests/
a_solver_failure_says_where.rs` uses $R_{on} = 10^{-15}\,\Omega$ instead, which leaves the
elimination a pivot of about $-R_{on}/2$, below the $10^{-12}$ tolerance.

## Prevention

[#199](https://github.com/GLODI-Engineering/general-simulator/issues/199): the fold checks the
state it solved for, and a non-finite unknown is `DaeError::NonFiniteState` (code
`non-finite-state`), raised inside the fold so it is located like every other solve failure —
step, instant, switch configuration, and `fields.unknowns` naming what went non-finite. The CLI
exits `4` for it and writes no row for that step. Pinned by
`crates/dae-runtime/tests/a_non_finite_state_is_a_failure.rs` and, through the real binary, by
`diagnostics_cli.rs`'s `a_run_whose_state_went_non_finite_fails_and_says_which_unknowns`.

[general-mna#110](https://github.com/GLODI-Engineering/general-mna/issues/110) then fixed the
pivot search itself: `general_mna::factor` refuses a `NaN` or infinite candidate as
`FactorError::NonFinite { column, row }` instead of ranking it. This repository reports that as
`DaeError::NonFiniteMatrix`, code `non-finite-matrix`
([#220](https://github.com/GLODI-Engineering/general-simulator/issues/220)), located like the
others and naming the unknown of the column the entry was met in. The infinity is a pivot
candidate in **both** decks, so the series and parallel forms of the mistake now fail with the
same code — they used to be `non-finite-state` and `linear` — before any `NaN` or exact zero is
computed. Pinned by `crates/dae-runtime/tests/a_non_finite_matrix_entry_is_its_own_failure.rs`
and `diagnostics_cli.rs`'s `a_run_whose_matrix_met_an_infinite_entry_fails_and_says_which_unknown`.

The state check stays as the backstop for what a factorisation cannot see: a matrix it accepted
whose solve still overflowed (`a_non_finite_state_is_a_failure.rs` pins it with a
$10^{308}\,\text{A}$ source into $10^{10}\,\Omega$). This repository's own elimination,
`continuous-blocks`' `state_space::dense_solve`, had the same search and refuses a non-finite
candidate before ranking one since #199.

## References

- `crates/dae-runtime/tests/a_solver_failure_says_where.rs` — the parallel deck, as the fixture
  for a located singular-matrix diagnostic.
- `general-mna`'s `builder.rs`, the `SwitchState::On` arm: `stamp_admittance(...,
  resistance.reciprocal())`.
- general-simulator#187 (a solve failure says where) and #199 (the missing non-finite check).

## History

- 2026-12-10: general-mna#110 refuses a non-finite pivot candidate; #220 reports it as
  `non-finite-matrix`, so both decks now fail with one code at the factorisation.

- 2026-12-09: The `NaN` half made a located failure (#199); `dense_solve` in
  `continuous-blocks` no longer chooses a non-finite pivot.
- 2026-12-09: Discovered while building the deliberately singular circuit for #187's test, by
  comparing four candidate decks for one that fails *reportably*.
