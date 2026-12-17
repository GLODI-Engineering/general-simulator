# Rules and ratings: making a wrong run say so

A transient simulation almost never refuses to produce an answer. Gate two switches of the same
leg together and you get a waveform; run an inductor at six times its rating and you get a
waveform; saturate a core the model knows nothing about and you get a waveform. Every one of
them looks like the others, and the thing that makes them wrong is invisible in the output.

A rule is a question asked of every solver step, whose answer is recorded with the time it
became true. If nothing is asked, nothing is found — so a deck's rules are part of the deck,
written in the netlist beside the circuit they describe.

There are two syntaxes, and they compile to exactly the same thing:

- a **`kind=rule` card**, which says everything explicitly and can watch anything;
- a **rating on the device line**, which is shorter and is where a datasheet number belongs.

## If you drew the circuit instead of writing it

This chapter is about a netlist, and a netlist is not the only way to reach this engine: a
schematic drawn in [Omni Schematics](https://github.com/GLODI-Engineering/omni-schematics)
compiles to one. Not everything below survives that trip yet, and the half that does not is
worth knowing before you plan around it.

| | from a drawing | by writing the netlist |
|---|---|---|
| `i_max`, `i_sat` on a device with a branch current | **yes** | yes |
| `v_max` on any two-terminal device | **yes** | yes |
| `hold`, `on_violation`, `severity` beside a limit | **yes** | yes |
| `above`, `outside` on an arbitrary expression | not yet | yes |
| `switch_timing`, `forbidden_state`, `required_path` | not yet | yes |
| `body_diode`, `commutation_order`, `rate_of_change` | not yet | yes |
| `per_period` — `rms`, `integral`, … over a cycle | not yet | yes |
| every `kind=measure` type | not yet | yes |

The split is not arbitrary. A rating is a property of one component, so it is written on the
component — in the editor's inspector, in the same place as its inductance. Every form in the
lower half names two or more devices, or an expression, or a window in time, and belongs to none
of them; the editor will carry those in a list beside the schematic rather than on any symbol,
which is a panel that is not built yet. The reasoning is recorded in
[`gsim-core`'s decision 0004](https://github.com/GLODI-Engineering/gsim-core/blob/master/docs/decisions/0004-how-a-drawn-schematic-carries-a-rule.md).

Nothing in the lower half is *unavailable* to a drawn circuit: compile the schematic to a
netlist, add the cards, and run that. What is missing is the round trip — edit the drawing and
the cards are not in it.

## Ratings on the device line

```text
Ls a b 36u i_max=60 i_sat=70 on_violation=console
```

That is one inductor and two limits. The fields:

| field | means |
|---|---|
| `i_max` | the element's current, in amps, may not exceed this magnitude |
| `i_sat` | the same, as a second threshold — a part rated for 60 A may saturate at 70 A |
| `v_max` | the voltage **across** the element may not exceed this magnitude |
| `on_violation` | what to do: `log`, `console`, `stop`, `pause` |
| `severity` | `info`, `warning`, `error`, `fatal` |
| `hold` | ignore an excursion shorter than this |

Three things about them are worth knowing before you write one.

**A rating is a limit on magnitude.** `i_max=60` means $|i| \le 60$, not $i \le 60$. A buck
inductor's current never goes negative and either reading would do; a dual-active-bridge
inductor's current is symmetric about zero, and a signed limit would watch $-70$ A go past a
60 A rating without a word.

**A rating is an error by default**, where a `kind=rule` card defaults to a warning. The number
came off a datasheet; exceeding it is not a matter of taste. The process exit code is therefore
`2` after a run that violated one, and `0` after a run that did not — enough for a script to
tell a trustworthy result from a plausible-looking one.

**A current rating goes on any device that carries a current.** `V`, `L`, `E` and `H` carry a
branch current as an MNA unknown. For a resistor, a capacitor, a diode, an ideal switch, a current
source and a `G` or `F` source, the run computes the current from each step's solution (see
[Element currents](reading-output.md#element-currents)). A rule reads that current on every step,
the same way it reads a solved one. So a switch can be rated where it is declared, with no sense
source:

```text
DSW in sw idealswitchmodel i_max=1.5
```

The rule reads the switch's current even with `--currents branches`, which only stops those
columns from being written. A rating on a mutual inductance `K` is refused at load, because a `K`
has no current of its own:

```text
line 6: device 'K1': a current rating needs a current, and device K carries none of its own
(V, L, E, H, R, C, D, I, G and F do). Rate the element that carries the current.
```

It is refused rather than accepted and ignored. In the end-of-run table, a rating that was never
evaluated reads exactly like a rating that was never exceeded.

## `kind=rule` cards

A card can watch anything the waveform carries, and can express the conditions a rating cannot:

```text
R_ileg  kind=rule type=above  target=I(L1) max=60 unit=A severity=error
R_bus   kind=rule type=outside min=390 max=410 target=V(bus) unit=V after=5m
R_leg   kind=rule type=forbidden_state switches=DSH,DSL action=stop severity=fatal
R_dead  kind=rule type=forbidden_state switches=DSH,DSL min_deadtime=200n
R_path  kind=rule type=required_path switches=DSH,DSL current=I(L1) i_min=1
```

`type=` is one of `above`, `below`, `outside`, `inside`, `forbidden_state`, `required_path`,
`switch_timing`, `rate_of_change`, `body_diode`, `commutation_order` or `per_period`.
The first four take a `target=` naming any column the CSV has — a node voltage `V(node)`, a
branch current `I(element)`, a voltage across a pair `V(p,n)`, or a block output by its own name.
Three quantities are computed rather than read from a column, and any rule that takes a
`target=` accepts them: a switch's or diode's conduction loss `P_cond(NAME)` (see
[Losses](losses.md)), whether a block is clamping, `clamped(NAME)` (see
[below](#clampedname-a-controller-held-on-its-limit)), and the power an element absorbs,
`P(<element>)` (see [Element powers](reading-output.md#element-powers)), on every step whether or
not `--powers all` writes it.

A leading minus reads any of these negated. An element power follows the passive sign
convention, so a source that delivers reads negative and `-P(VIN)` is the power it delivers:

```text
PR1   kind=rule type=above target=P(R1) max=3 unit=W severity=warning
ETA_P kind=rule type=efficiency in=-P(VIN) out=P(R1) min=0 max=1 period=2e-3
```

`forbidden_state` and `required_path` are the multi-component rules: they are about a
*relationship* between switches rather than a quantity.

- `forbidden_state switches=DSH,DSL` reports whenever more than `max_on` of them conduct at
  once (default 1) — shoot-through on a bridge leg, which is the failure that destroys hardware
  and which a simulation will otherwise simply absorb.
- The same rule with `min_deadtime=200n` reports a *handover faster than* 200 ns, including a
  handover with no dead time at all, where one switch turns on in the same step the other turns
  off. There is no all-off interval to measure there, so the check looks for the handover
  itself.
- `required_path switches=D1,D2 current=I(L1) i_min=1` reports the opposite mistake: a current
  of at least 1 A with no device left to carry it.

### `switch_timing`: when a switch changes, not what state it is in

```text
T_sh kind=rule type=switch_timing switches=DSH,DSL min_on=300n min_off=300n \
     f_min=18k f_max=22k
```

Three questions with one answer, because all three are read off the same record of resolved
transitions:

| field | reports |
|---|---|
| `min_on` | a conducting interval shorter than this |
| `min_off` | a non-conducting interval shorter than this |
| `f_min`, `f_max` | a measured switching frequency outside the band |
| `require_commutation` | a switch that held one state for the whole run (default: yes) |

**`require_commutation` defaults to yes**, and is the one to leave on. A gate that never
reaches its switch is the most common cause of a converter simulation that produces a plausible
wrong answer — a `ctrl=` naming the wrong block, a modulator whose output never crosses the
gate's threshold, a constant left at zero during debugging. What then runs is a different
circuit, usually one with a permanently open switch, which still charges and still settles. The
waveform of such a run looks entirely reasonable:

```text
[100.0000 us] ERROR DSW.T_sw  at 0.0000 transition(s)  limit 1.0000 transition(s)
              [DSW never commutated -- it stayed open for the whole run]
```

It also guards the other two checks: a switch that never commutated cannot have produced a
measurable on-time or frequency either, so a rule that asked for those and stayed quiet would
be reporting a pass it never established.

**Minimum on and off times** are about the device rather than the circuit. A real switch needs
driver propagation, bootstrap charging and current-sense blanking; a modulator asking for a
50 ns on-pulse from a device that needs 300 ns does not get a short pulse, it gets an
unpredictable one, and the duty cycle the simulation settled on describes a converter nobody
can build. The report carries the pulse that was actually delivered:

```text
[14.4000 us] WARN DSW.T_sw  at 4.4000 us  limit 6.0000 us
             [DSW was on for 4.4 us, 6 us required]
```

An interval already in progress at the first step is not judged — it began before anything was
watching, so its length is not a measurement.

**The switching frequency** is measured from the transitions, not read from the modulator's
`freq=`. With a closed loop it is an outcome rather than a setting: a hysteretic or
current-mode loop can double its frequency under one load and halve it under another, and the
magnetics, the losses and the EMI filter were all designed for a number nobody checked
afterwards. Two transitions make a period, and the window is the interval actually observed.

### `rate_of_change`: how fast a quantity may change

```text
R_cut kind=rule type=rate_of_change target=I(L1) max_slope=1e7 unit=A/s
```

The general form of the cut-current check. Open every switch in an inductor's path and the
current has nowhere to go; the solver answers with whatever voltage the stamp implies rather
than with an error, and the result is the enormous spike everyone has seen and that is
routinely blamed on the solver rather than on the netlist.

`required_path` catches that case when the switches that should have been conducting can be
named. This catches it from the other side, off the solution: a current step through an
inductance implies $v = L \, \mathrm{d}i/\mathrm{d}t$, so a bound on the slope is a bound on
that voltage. It is judged on magnitude, because a cut current collapses as violently as it
surges.

Pick the bound from the circuit, not from taste. A buck inductor with 9 V across 22 µH slews at
$9/22\,\mu \approx 4.1 \times 10^5$ A/s, so a bound of $10^7$ A/s leaves ordinary operation
alone and still catches a cut.

### `body_diode`: a switch that is off and conducting anyway

```text
B_dsl kind=rule type=body_diode switches=DSL currents=I(VSL) i_min=10
```

Not a fault by itself — it is exactly how a synchronous bridge freewheels during dead time, and
how every unsynchronised commutation is survived. It becomes a finding when the current is
large, because then it is either a sync FET whose channel was never turned on (so the losses
are the diode's, several times what the design assumed) or a path nobody intended.

`currents=` names one current per switch, in the same order, because **a switch's own current is
not an MNA unknown**. Only `V`, `L`, `E` and `H` carry one. The way to observe a switch current
is the standard one, and the engine suggests it when asked for such a current directly: put a
0 V source in series with the device and probe that.

```text
VSL mid sl 0
DSL sl 0 idealswitchmodel
```

Only a commanded-*off* switch can produce this finding, and that is not a limitation of the
rule but of what the question means: a switch commanded on is stamped as a plain resistance
conducting in both directions, so it cannot fail to conduct.

### `commutation_order`: the order switches take over the current in

```text
C_ord kind=rule type=commutation_order sequence=S1,S2,S3,S4
```

Multi-step commutation — a current-source inverter, a matrix converter, any four-step sequence
— is correct only if the transitions happen in the stated order. Out of order it still
simulates, and the answer is wrong in a way nothing in the waveform reveals.

The order is cyclic, and its phase comes from the first turn-on observed rather than from the
first entry of the list: a run that begins midway through a sequence has not got the order
wrong. After a departure the rule resynchronises to what actually happened, so one mistake
produces one finding rather than one per transition for the rest of the run.

### `per_period`: the measures that only mean something over a cycle

```text
P_vs  kind=rule type=per_period target=V(p,n) measure=integral period=10u \
      min=-1u max=1u unit=Vs
P_rms kind=rule type=per_period target=I(L1) measure=rms sync=DSH max=60 unit=A
```

Every check above judges an instant. The quantities that actually say whether a converter is
working are averages over a switching period, and the failure that motivated this one is a real
one: a transformer's magnetising current drifting from 40 A to 245 A over a run, with every
instantaneous rule passing throughout. Nothing was over a limit at any moment. What was wrong
is that the volt-seconds applied to the winding did not sum to zero over a period, so each cycle
left a little more flux than the last.

$$\int_{t}^{t+T} v \, \mathrm{d}t \approx 0$$

is the statement, and `measure=integral` with a tolerance is the rule.

| `measure=` | computes |
|---|---|
| `integral` | $\int x \, \mathrm{d}t$ over the period — volt-seconds, for a winding |
| `rms` | what a component is rated by, as opposed to its peak |
| `mean` | for a DC-link current or an output voltage |
| `abs_mean` | the mean of the magnitude, which is what a thermal estimate wants |

**What a period is** must be said, one way or the other:

- `period=10u` — stated outright, for an open-loop converter at a fixed frequency. The boundary
  is *split*: the sample at the end of the period is interpolated between the two steps either
  side of it, so the measure is over exactly one period. Closing at the step that noticed
  instead would carry a stray step's worth of integral into the result, which for a near-zero
  volt-second balance is not a small error.
- `sync=DSH` — each period runs from one turn-on of that switch to the next. With a closed loop
  the period is an outcome rather than a setting, so this is the only honest boundary. The
  fragment before the first turn-on is not measured: it is part of a cycle that began before
  anything was watching.

**On the numbers agreeing with `kind=measure`.** These are accumulated as the run goes rather
than computed over a stored trace — buffering a period per rule would be unbounded, and at
10 ns steps a 50 Hz period is two million samples. The per-segment forms are
`gs-waveform-measurements`' own, including the exact integral of a squared linear segment,
$\frac{\Delta t}{3}(v_0^2 + v_0 v_1 + v_1^2)$, rather than a trapezoid of the square. A test
asserts the streaming result and that library's batch result agree to twelve digits on the same
data, so a `kind=measure` RMS and a per-period RMS over the same window do not disagree in their
last digits by a quadrature rule nobody chose.

One number worth expecting: on a sampled square wave the transition between two samples
interpolates linearly through zero, and its contribution is exactly nothing — so a 60/40
asymmetric square wave of ±10 V integrates to $1.9\,T$ rather than $2\,T$ volt-seconds. That
is a property of the samples, not of the accumulator.

### `clamped(NAME)`: a controller held on its limit

```text
PI    kind=pid in=ERR kp=10 ki=10000 kd=0 n=100 clamp_lo=0 clamp_hi=5
CLAMP kind=rule type=per_period target=clamped(PI) measure=mean period=5m max=0.8 \
      severity=error
```

A saturation touched at a peak each cycle is normal. A controller sitting on its limit for most
of the run is not controlling anything, and its waveform looks stable precisely because the loop
is open in effect. Nothing about a single sample says which of the two a run is, so the check
is about *how long*, over a window you choose.

`clamped(NAME)` is a quantity, $c_k \in \{0, 1\}$ on step $k$:

$$c_k = \begin{cases} 1 & \text{if the block's output differs from its unclamped value} \\ 0 & \text{otherwise} \end{cases}$$

| `NAME` is a | $c_k = 1$ when |
|---|---|
| `kind=saturation` | the input is past $\pm$`limit` |
| `kind=limit` | `in1` is outside the span of `in2` and `in3` |
| `kind=pid` | the anti-windup clamp acted: the step that would have pushed the output further past `clamp_lo`/`clamp_hi` was refused and the output clamped |
| `kind=discretepid` | the same, decided at each sample and held with the output until the next |

For a vector input to a `saturation` or `limit`, $c_k = 1$ when any element is clamped.

The mean of a 0/1 quantity over a window is the fraction of that window it spent at 1:

$$\frac{1}{T} \int_{t}^{t+T} c \, \mathrm{d}t$$

So `measure=mean max=0.8` is "clamped for more than 80% of any period", with the period stated
(`period=`) or synchronised to a switch (`sync=`), exactly as for any other `per_period` card. For
a control loop the right window is a few loop time constants, not a switching period: a PI
output can rail for a whole switching period during every normal transient.

Run on the deck above (a PI around a plant $1 / (10^{-3} s + 1)$), with a reference of 10 the
plant can never get there, because its output is at most the clamp's 5, and every window
reports:

```text
[5.0010 ms] ERROR clamped(PI).CLAMP  at     1.0000  limit 0.8000  [mean of clamped(PI) over the period 1 us .. 5.001 ms]
```

With a reference of 2 the PI is clamped only at start-up, for 7.1% of the first 5 ms, and the
rule passes. `type=above target=clamped(PI) max=0.5` on the same deck reports the start-up
clamp itself, if an instant is what you want to see.

`NAME` has to be one of those four kinds. Anything else is refused before the run starts, with
the card's line:

```text
error: line 7: rule 'CLAMP': clamped(REF) names a kind=const block, which has no clamp -- clamped() reads a kind=saturation, kind=limit, kind=pid or kind=discretepid block
```

Nothing is judged unless a card asks: there is no built-in "clamped too long" warning, because
every threshold and window would be somebody's false positive, a deliberately rail-to-rail
design included. A deck with no `clamped(...)` quantity pays nothing for it.

### Qualifiers

Available on any card, and `hold` on a rating:

| field | means |
|---|---|
| `hold` | the condition must hold this long before it is reported |
| `hyst` | leave only once the value has come back past the limit by this much |
| `after`, `before` | ignore the rule outside this window — `after=5m` skips start-up |
| `max_events` | stop writing records after this many; the summary still counts them all |
| `stop_after` | turn `action=stop` into a stop only on the Nth violation |

`hold` is the one to reach for first. A switch model can produce a 20 ns numerical spike that is
not a real overload, and a rule that reports it trains its reader to ignore the log.

## How a bound is named

There is one rule, and every rule type follows it:

> **A bound on whatever `target=` names is `min` or `max`. A bound on a quantity the card does
> not name in `target=` carries that quantity's prefix.**

So:

| rule type | `target=` names | its bounds |
| --- | --- | --- |
| `above`, `below` | the quantity | `max`, `min` |
| `outside`, `inside` | the quantity | `min` and `max` |
| `per_period`, `efficiency` | the quantity | `min` and `max` |
| `switch_timing` | switches | `f_min`, `f_max`, `t_min` ... |
| `body_diode` | switches | `i_min` |
| `zvs` | switches | `v_max` |
| `rate_of_change` | the quantity | `max_slope` |

The prefixed names are not inconsistencies. A card whose `target=` names *switches* cannot
write a bare `max=5`, because nothing would say which quantity — a frequency, a current, a
voltage — or which unit that 5 is in. `rate_of_change` is the subtle case: its `target=` is a
quantity, but the bound is on the **derivative** of that quantity, so `max_slope` earns its
prefix by naming something different from the target.

`limit=`, `low=` and `high=` used to exist and are now errors that name their replacement:

```text
error: line 12: rule 'EXPECT': field 'low' no longer exists -- write 'min'. Every bound on a
rule's own target is 'min' or 'max', on every rule type
```

They were removed rather than kept as aliases because three names for one concept is how
somebody writes the obvious thing and gets a parse error from a feature that otherwise works
perfectly.

## A deck is its own regression test

A rule whose bound is an *expectation* rather than a limit turns a deck into a test, because a
violated rule at `error` severity exits non-zero:

```text
EXPECT kind=rule type=outside target=V(out) min=4.0 max=5.0 after=3e-3 severity=error
```

On a buck that settles to 4.8 V:

```text
  V(out).EXPECT                passed
1 rule(s): 0 violated, 1 passed          → exit 0
```

With the expectation wrong on purpose (`min=9.0 max=10.0`):

```text
  V(out).EXPECT   ERROR  1 time(s), 2.0000 ms total, worst 4.4834 at 4.1838 ms
1 rule(s): 1 violated, 0 passed          → exit 2
```

`general-simulator deck.cir` in CI needs no wrapper script and no separate assertion file.
`after=` supplies the "after 5 ms" part of *"the bus is between 390 and 410 V after 5 ms"*, and
`hold=` is there for an assertion that should tolerate a brief excursion.

## The one check you do not have to ask for

Every rule above compares a value against a limit, and **every comparison against a `NaN` is
false** — `NaN > limit` and `NaN < limit` both. So a run whose state has stopped being made of
numbers finds no violations, summarises as `passed`, and exits 0, while its waveform file
carries a column of `NaN` that a plotting tool draws as a gap and a reader takes for a
rendering artefact.

So the finite check is on by default, on every step of every deck, and it needs no card:

```text
[100.0000 ns] FATAL BAD.finite  at NaN  limit inf
              [BAD is not a number, so every later value is meaningless and every
               rule comparing one is false. The run stops here.]
abandoned at step 0 (t = 100 ns): 'BAD' is not a finite number.
```

It covers both the solved state and the block outputs. A non-finite **solved state** is caught
one step earlier, by the engine itself: the run fails with `error: NonFiniteState: ...`, names
the unknowns that went non-finite and the step, instant and switch configuration it happened
in, leaves a `non-finite-state` record on the event stream, and still exits **4**. A circuit
matrix that holds a non-finite entry — almost always a conducting ideal switch with `r_on = 0`,
whose conductance $1/R_{on}$ is infinite — is refused before it is solved, as
`error: NonFiniteMatrix: ...` with a `non-finite-matrix` record naming the unknown, and exits
**4** too. The
`FATAL ... .finite` line above is then what you see for a non-finite **block output**. A block output is the worse case: it is
not part of the solution, so nothing else examines it, and next step it reaches the circuit
through a gate or a source value. `sqrt` of a negative, `inv` of zero and `ln` of zero all
produce one, and none of them refuses.

When that block output drives the circuit, through a `kind=sig2phys` converter feeding a source
value or a gate, it is caught before the circuit is solved with it, rather than after the solve
has turned it into a non-finite state:

```text
error: NonFiniteDrive: 'BAD' is not a finite number, and it drives the circuit through the converter `VDRV`, so the run was stopped before solving with it -- at t = 500 us, step 499. Look at what `BAD` computes at this instant: ...
```

Its record is the same `non-finite-block-output` diagnostic, with `fields.converter` naming the
converter, and the run exits **4**.

A non-finite block output leaves a record on the event stream too, whether or not the deck has
a `kind=rule` card: one `non-finite-block-output` diagnostic, naming the block in
`where.element`, the step and instant in `when`, and the output column in `fields.output`. That
column is the block's name, a secondary output's name, or `NAME[i]` for one element of a vector.
The value is not in it, because a `NaN` is not a JSON number. Its `message` is the "abandoned"
sentence above, word for word. For the example above, run with `--events`:

```json
{"record":"diagnostic","stage":"solve","code":"non-finite-block-output","severity":"error",
 "where":{"element":"BAD"},"when":{"time":1e-7,"step":0},"fields":{"output":"BAD"},
 "message":"abandoned at step 0 (t = 100 ns): 'BAD' is not a finite number. Nothing in the waveform after this point means anything."}
```

With a rule card, the stream also keeps the `FATAL BAD.finite` event the rules reporter writes,
so a reader of either shape finds the failure.

The exit code is **4**, its own, because 3 and 4 mean opposite things to whatever reads them: 3
is a rule doing its job on a run that behaved as the deck said it would, and 4 is a run with no
result at all.

The rules engine has its own guard for the same problem: a non-finite sample counts as an
*unreadable* one, so a rule watching a quantity that has gone to `NaN` reports `NOT EVALUATED`
rather than `passed`. That matters for a block output nobody stops on, and for any other
program using the engine.

Why it is not opt-in, when everything else is: every other rule is written by someone who
suspected something. Nobody suspects a `NaN`, and a run that produced one has no result to
report, so there is nothing an opt-in would protect.

## Two requests a block cannot honour, said once

Two blocks answer a value they cannot represent with a clamp, and until now they did it
silently:

- **A modulator duty outside $[0, 1]$.** `kind=pwm` and `kind=pspwm` clamp the duty, so a
  controller whose own clamp is wrong, or whose output is scaled before it reaches the modulator,
  drives a gate held on (or off) for the whole period while the waveform looks like a converter
  running.
- **A `kind=table` read outside its first and last `x`.** The table holds its nearest endpoint's
  `y` rather than extrapolating, so a table that did not cover the operating range stops
  following its input.

Neither clamp has changed: the block computes exactly what it did before. What is new is that
the first time each block is asked for such a value, the run says so, once:

```text
warning: block 'PWM1' was asked for a duty of 1.4 at step 0 (t = 10 us), outside [0, 1]: it uses a duty of 1 instead, so its main output is held on for the whole period, less any dead time. Reported once for this block
warning: block 'TBL' was read at x = 4 at step 3 (t = 40 us), above its last point x = 3.5: it answers that point's y, held rather than extrapolated, so the table does not cover the range it is used over. Reported once for this block
```

With an event stream (`--events`, or a deck with a `kind=rule` card), each is also a diagnostic
record of severity `warning`, code `duty-out-of-range` or `table-input-out-of-range`, naming the
block in `where.element`, the step and instant in `when`, and the value and the bound it went
past in `fields` (`duty` or `x`, and `bound`; `index` too for one element of a vector table
input). They are not rule findings: they do not count towards `--fail-on`, and the exit code is
the one the run would have had. Later excursions of the same block are not reported, so a
duty that leaves $[0, 1]$ every cycle is one line, not one per cycle.

## What a run produces

Events are written as they happen, to `<deck>.events.jsonl` and `<deck>.events.txt`, and at
`console` severity to stderr. Both paths can be asked for instead — `--events <path>` and
`--events-text <path>`, independently; see
[Command-line flags](cli-reference.md#--events-asking-for-the-event-stream-instead-of-finding-it).

The `.jsonl` file is one JSON object per line, and **every line says which shape it is** as its
first field:

```json
{"record":"event","time":6.93e-5,"step":69,"rule":"R_vb","target":"V(b)","kind":"enter", ...}
{"record":"summary","rule":"R_vb","target":"V(b)","severity":"warning","entries":3, ...}
```

`record` is `"event"` for a violation edge during the run and `"summary"` for the one line per
rule written at the end. Filter on it rather than on which fields happen to be present: an
event always carries `kind`, a summary always carries `entries`, and the two shapes are
otherwise free to grow.

```text
[33.7782 us] ERROR L1.i_max           enter  3.5079 A  limit 3.5000 A
[34.8724 us] ERROR L1.i_max           leave  3.6528 A  for 1.0942 us (peak 3.6528 A)
```

The label is the component, then the rule. An `enter` carries the interpolated crossing time —
the moment the limit was passed, found between solver steps, not the step that noticed — along
with the step number, so the run can be reproduced to that step. A `leave` carries how long the
excursion lasted and its peak.

Then the table, which is the part worth reading first:

```text
--- rules ---
  L1.i_max                     ERROR   3 time(s), 4.8928 us total, worst 3.8190 A at 44.1000 us
  L1.i_sat                     passed
  C1.v_max                     ERROR   2 time(s), 195.5163 us total, worst 5.5207 V at 96.0000 us
3 rule(s): 2 violated, 1 passed
```

Every rule appears, including the ones that found nothing. `passed` means the question was asked
and the answer was no; `NOT EVALUATED` means the quantity was never there to read, which is a
problem with the rule rather than with the circuit.

Exit codes: `0` nothing at or above the failing severity, `2` something at it or above, `3` a
rule stopped the run, `4` the run went non-finite and was abandoned.

**`--fail-on <severity>`** chooses which severity makes the process exit `2`. It defaults to
`error`, so without the flag a warning is reported and the run still succeeds, which is what a
`warning` is for. A CI job that wants warnings to fail the build passes `--fail-on warning`; one
that only cares about a run being abandoned passes `--fail-on fatal`. A rule that *ends* the run
still exits `3` and a non-finite state still exits `4` whatever this is set to — those are facts
about the run, not judgements about severity.

## Stopping, adjusting, and carrying on

`action=stop` (or `on_violation=stop`) ends the run at the violation — and still writes the
waveform, the event log and, if asked, the checkpoint. So the interesting workflow is:

```bash
general-simulator deck.cir --mode transient --tfinal 3e-4 --dt 1e-7 \
    --checkpoint-out run.ckpt
# → exit 3: stopped by rule 'L1.i_max'

# raise the limit, or widen the dead time, in deck.cir — then:
general-simulator deck.cir --mode transient --tfinal 3e-4 --dt 1e-7 \
    --resume run.ckpt
```

Editing a limit does not invalidate the checkpoint. A checkpoint refuses to load into a deck it
did not come from, and that identity is a hash over the deck's statements — but rule cards and
device ratings are removed before the hash is taken, precisely so that adjusting a limit and
resuming is possible. Editing the *circuit* does invalidate it, which is correct: that state
belongs to the circuit it came from.

The resumed run continues bit-identically: stopping at a violation and resuming reproduces the
uninterrupted trace exactly, row for row.
