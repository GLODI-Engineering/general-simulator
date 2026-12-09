# Fixed vs. adaptive time stepping

`general-simulator` steps a transient run one of two ways: a fixed step size you choose
(`--dt`), or an adaptive, local-truncation-error-controlled step size the solver chooses for
itself (the default whenever `--dt` is omitted). This chapter covers both, the flags that tune
adaptive stepping, `--out-every`'s deliberately separate job, and a real, honest case where
adaptive stepping simply doesn't work well — not a bug, a genuine numerical-stiffness limit
worth knowing about before you hit it on a real circuit.

## `--dt <fixed>`: deterministic, the right default while developing a netlist

`--dt` fixes the step size for the whole run: deterministic, exactly reproducible, and the
easiest to debug against — the same `.cir` file with the same `--dt` always produces exactly the
same output, which matters while you're still finding out whether a new netlist is even correct.
`general-simulator first.cir --mode transient --tfinal 0.5 --dt 0.01` (from [Your first
netlist](first-netlist.md)) is this mode.

Picking `--dt`: resolve the fastest thing in the circuit — a switching period, a current-loop
bandwidth — with enough samples per cycle that the waveform you're looking at is actually
trustworthy, not an aliased or under-resolved approximation of it. An under-resolved fixed `--dt`
doesn't fail loudly: it just quietly misses fast transitions, the same way any fixed-step
simulator would. `--dt` and any `--dt-max`/`--dt-min`/`--dt-init`/`--reltol`/`--abstol` flag are
mutually exclusive — you're choosing one stepping strategy, not blending both.

## Adaptive stepping (omit `--dt`): small steps where it matters, large where it's settled

Omit `--dt` (optionally tuning `--dt-max`/`--dt-min`/`--dt-init`/`--reltol`/`--abstol`) for
adaptive step-size control instead — the same local-truncation-error approach every real
SPICE-family tool defaults to: small steps where the solution is changing fast, large steps
where it's settled. Worth switching to for a long run with widely varying timescales, where a
fixed step fine enough for the fast parts would waste enormous effort resolving the boring, flat
parts of the same run at the same resolution.

The five tuning flags (`crates/dae-runtime/src/step_control.rs`'s `AdaptiveConfig`):

- `--dt-init` — the very first trial step size.
- `--dt-min` — the floor: if the controller would want to shrink below this, it accepts the
  result anyway rather than looping forever chasing a smaller step. A run that only converges
  below `dt-min` needs a smaller `dt-min` or looser tolerances, not an infinite retry.
- `--dt-max` — the ceiling: the largest step the controller will ever propose, however settled
  the solution looks.
- `--reltol` / `--abstol` — together form the per-unknown error scale

  $$\text{abstol} + \text{reltol} \cdot \max(|x_t|, |x_{t+dt}|)$$

  the same `RELTOL`/`ABSTOL` idea every SPICE-family tool exposes.
  `reltol` alone isn't enough for a signal that legitimately crosses zero in its own course (an
  AC-coupled voltage, an inductor current) — `abstol` is the floor that keeps step control
  meaningful there.

Leaving all five unset derives sensible defaults from `--tfinal` alone
(`AdaptiveConfig::from_t_final`):

$$dt_{max} = \frac{t_{final}}{1000}, \quad dt_{init} = \frac{dt_{max}}{100}, \quad
dt_{min} = dt_{max} \times 10^{-9}, \quad \text{reltol} = 10^{-3}, \quad \text{abstol} = 10^{-9}$$

— $dt_{max}$ is roughly the point count a typical fixed SPICE run would use, $dt_{init}$ starts
conservatively since nothing about the circuit's own timescale is known yet. That last default
is exactly what makes the caveat below bite on a large-signal circuit —
`abstol` sized for one circuit's own signal magnitudes doesn't automatically transfer to another.

**`--max-steps N`** caps how many accepted adaptive steps one run may take (default
10,000,000) before aborting with `DaeError::AdaptiveStepStalled` instead of growing its
in-memory row trace without limit — a real safeguard, not a theoretical one: a stalled step
controller (or a pathological netlist/tolerance combination) grew an actual run's memory use
without bound before this flag existed. Only relevant under adaptive stepping — `--dt` runs a
fixed, precomputed number of steps and can't stall this way.

## Adaptive stepping now lands exactly on discrete/PWM edges

A real, recently-fixed bug worth knowing existed even though it's fixed: `TimeStep::Adaptive`
could previously miss a discrete or PWM gate edge outright once `dt_max` approached or exceeded
a switching period — the step controller had no notion that anything *discrete* was about to
happen partway through a large candidate step, so it could step clean over a transition. The fix,
`earliest_next_event_dt` (`crates/dae-runtime/src/block_graph.rs`), computes the earliest
relative `dt` at which a `kind=pwm`/`kind=pspwm` gate edge or a fixed-sample-rate block's next
sample hit would occur, and clamps the adaptive controller's candidate step to land exactly on
it instead — a real, previously-open correctness gap, not a performance tweak. `kind=vco`
(a continuous ramp, no discrete edge to land on) is deliberately excluded from this clamp, since
there's nothing discrete about its own output to miss.

## A block sampled faster than the step is reported, once

A block with its own `ts=` runs on its own clock, and since 0.17.0 a fixed `--dt` honours that
clock in the long run whatever the ratio of the two: the hits land on the nearest step to each
true multiple of `ts`, and the error never accumulates. The one period a step cannot honour is a
period **shorter** than the step, $t_s < \Delta t$. The block asks to run faster than the
simulation advances, and the most that can happen is one run per step — a $1\,\mu\text{s}$
control loop under a $10\,\mu\text{s}$ step runs ten times slow, with every discrete integrator in
it running at the wrong gain.

That is still the best available answer, so the run carries on. What it does not do any more is
carry on silently: the first step on which a block's period is overrun produces one line on
stderr,

```text
warning: block 'CTRL' has a sample period of 1e-6 s, shorter than the solver step of 1e-5 s taken at step 0 (t = 1e-5 s): it runs at most once per step, 10x slower than its period asks for. Use a step no longer than 1e-6 s for it to run on its own clock
```

and, when the run has an event stream (`--events`, or a deck with a `kind=rule` card), one
diagnostic record of severity `warning` and code `sample-period-below-step`, naming the block in
`where.element`, the step and instant in `when`, and both numbers in `fields.ts` and `fields.dt`.
Once per block, not once per step. It is not a rule finding: it does not count towards
`--fail-on`, and the exit code is unchanged.

Under adaptive stepping the comparison is against the step that was **actually taken**, never
against `--dt-max` or `--dt-init`. The controller clamps every step onto the next sample hit (the
section above), so a `--dt-max` far longer than a block's period is honoured and says nothing.

## `ic=` and how a transient run starts

An `ic=`-declared capacitor voltage or inductor current changes what the very first step of a
transient run starts from, not just the netlist's own bookkeeping: see [Grammar
overview](netlist-grammar.md#ic-initial-conditions) for the full sign-convention and
assignment-semantics detail. The short version relevant here: the declared states are written
directly into the starting state vector and everything else starts at rest — the operating point
is skipped, not solved — and the circuit's own algebraic constraints (which a solved operating
point would already satisfy) are only re-imposed once the first backward-Euler step runs. This
applies identically whether that first step is fixed-size or the first adaptive trial.

## `--out-every N`: thins what's written, never what's computed

`--out-every N` writes only every Nth resolved point (default 1, every point). This is a
*completely different knob* from `--dt`/the adaptive settings, and conflating the two is a
common point of confusion:

- `--dt`/`--dt-max`/etc. control what gets **computed** — the actual integration step, which
  determines the numerical accuracy of the solution.
- `--out-every` controls what gets **written** — every step is still taken, the solution is
  unchanged, and `kind=measure` still sees every point; only serialization to the CSV/rawfile is
  skipped for the rows in between.

This exists because the timestep a circuit genuinely needs and the output rate a human or a
downstream tool needs can legitimately differ by orders of magnitude: verifying zero-voltage
switching needs a step below $r_{on} \cdot C_{oss}$ (0.4 ps at 1 mΩ and 400 pF), which is 3.75
million
steps across a 150 ns commutation window — while the measurement itself only needs a few
thousand points. Without `--out-every`, that run is affordable to *compute* and not to *write
down*. `kind=measure` results (see [Post-processing measurements](measurements.md)) are computed
from the full, undecimated trace regardless of `--out-every`.

## `kind=octblock` cannot run under adaptive stepping — permanently

Unlike `kind=cscript` (where `cscript_clone`'s absence is a fixable opt-in gap — see [The
CScript escape hatch](cscript.md)), `kind=octblock`'s incompatibility with adaptive stepping is
architectural and permanent: `DaeError::OctBlockDoesNotSupportAdaptiveStep`. Octave-side state
for an `octblock` instance lives in one shared `octave-cli` session, which is never cloned — a
rejected adaptive trial's own mutating calls into that session would otherwise silently persist
with no way to roll them back, unlike every other block kind's own state. There's no `.m`-file
convention that could make Octave's own shared global-struct state trial-cloneable the way
`cscript_clone` makes a C state pointer cloneable. Any netlist using `kind=octblock` needs a
fixed `--dt`; this isn't a bug to watch for a fix on.

## A real caveat: adaptive stepping can still be numerically impractical

Adaptive stepping is not a universal win, even after the edge-landing fix above. A real
investigation against a six-leg, 300-600 kHz phase-shift-PWM converter (an internal
phase-shift-PWM modulator comparison experiment, "Part 2: why
`TimeStep::Adaptive` doesn't work here") found adaptive stepping numerically impractical for that
circuit, honestly documented rather than papered over:

- A first attempt (`--dt-max 5e-6 --abstol 1e-9`, tolerances copied from an earlier,
  smaller-amplitude synthetic test without rescaling) drove the machine to roughly 11 GB RSS / 24
  GB swap in under 90 seconds and had to be killed — a 200 µs diagnostic window showed a median
  step size around 1.6 ns, over 2500× smaller than the requested `dt_max`, because the LTE
  acceptance criterion ($\text{abstol} + \text{reltol} \cdot |x|$) was dominated by an `abstol`
  far too tight for this circuit's actual $O(10\text{-}100\,\text{V})/O(1\text{-}5\,\text{A})$
  signal magnitudes.
- A second attempt with `abstol` rescaled to the circuit's real magnitudes improved a 200 µs
  diagnostic window from 104K to 34K steps — genuine, confirmed improvement — but the full
  20 ms run still had to be killed after 18 minutes at 10.9 GB RSS with 24 GB of swap in use,
  well past what the diagnostic window's own linear extrapolation predicted: this circuit's
  stiffness (six independently phase-shift-modulated legs, each with its own soft-switching
  zero-current/zero-voltage crossings) evidently gets substantially worse later in the AC cycle
  than the opening window suggested.

The honest conclusion from that investigation: `TimeStep::Adaptive`, even with the event-landing
fix, was not practical for that specific circuit at the full 20 ms scale on the machine
available — a second, independent numerical-stiffness problem, not the missed-edge bug the fix
targeted. Fixed stepping, with a `--dt` chosen conservatively relative to the switching
frequency, was the practical choice there instead. Two general lessons worth carrying forward:
`abstol`'s default (or a value copied from a different circuit) needs rescaling to your own
circuit's actual signal magnitudes before adaptive stepping is a fair test at all, and a
sufficiently stiff, frequently-switching circuit may simply cost adaptive stepping more than it
saves — try it, watch memory, and fall back to fixed stepping without a struggle if it's not
converging cheaply.

Fixed stepping isn't automatically safe either, to be clear: the same source notes that a `--dt`
fine enough to never miss an edge is a choice the user makes by hand, with no tool-side check —
exactly the failure mode the adaptive-side `earliest_next_event_dt` fix above exists to close on
the adaptive side. Neither mode is a free pass against an under-resolved step.

## Sizing a long run: steps per second, and how big the CSV gets

Fixed stepping makes a run's cost arithmetic rather than a guess, which is worth doing *before*
starting a twenty-millisecond job. Two numbers set it: how fast the solver takes steps, and how
many bytes each written row costs.

**Throughput** falls with the number of PWL devices in the circuit, because every step resolves
an LCP whose size they set. Measured on this machine (release build, fixed `--dt`, output to
`/dev/null` so serialization is excluded):

| deck | PWL devices | columns | steps/s |
| --- | ---: | ---: | ---: |
| inverting buck-boost | 2 | 8 | ≈ 45 000 |
| phase-shifted full bridge | 6 | 26 | ≈ 12 000 |
| dual active bridge | 8 | 30 | ≈ 12 000 |

So the wall time of a fixed-step run is roughly

$$t_{\text{wall}} \;\approx\; \frac{t_{\text{final}}}{\Delta t} \cdot \frac{1}{\text{steps/s}}$$

A 20 ms run of a 100 kHz converter at `--dt 10e-9` is $2\times10^{6}$ steps — about three
minutes at 12 000 steps/s, and proportionally worse as devices are added. Measure one short run
and extrapolate; the relationship is linear in the step count.

**Output size** is what usually bites first. A CSV row costs about 10–14 bytes per column, so

$$\text{bytes} \;\approx\; \frac{t_{\text{final}}}{\Delta t \cdot N_{\text{out-every}}}
\cdot n_{\text{columns}} \cdot 12$$

The dual-active-bridge deck above measured 308 bytes per row across 30 columns. At `--dt 10e-9`
over 20 ms that is $2\times10^{6}$ rows — **about 600 MB** — for a run whose computation takes
three minutes. Which is the point: *the output, not the solve, is the expensive part of a long
fixed-step run.*

### What to do about it

- **`--out-every N`** is the first lever, and it is free: every step is still taken and
  `kind=measure` still sees every point, so only the file shrinks. `--out-every 100` on the run
  above takes it from 600 MB to 6 MB with a bit-identical solution.
- **`--format raw`** is denser than CSV for the same data.
- **`kind=measure`** is better still when what you want is a handful of scalars. The measurement
  reads every point regardless of `--out-every`, so an RMS or an average computed in the netlist
  is both exact and nearly free, and the trace itself can be thinned hard or skipped.
- **Shorten the window instead of coarsening the step.** On a switching converter the step size
  is set by the physics you need resolved — see the discussion of under-resolved edges above —
  so a run that is too expensive is usually one that is too *long*, not one that is too finely
  stepped. `ic=` lets a run start at the periodic steady state rather than integrating through
  the startup transient to reach it.
