# doc-verify/pwm

Verification fixtures for the `PWM Modulator 1` component reference entry
(`general-mna/src/block_graph.rs`, `BlockKind::Pwm`). Run `test_pwm.py` before editing that
doc comment.

## Files

- `example.cir` — the doc comment's own `## Example`: 10 kHz, 30% duty, no dead time. Checked
  that `PWM1 + PWM1_comp == 1` at every sampled instant across a full period.
- `error_bad_outputs_count.cir` — `outputs=` with 3 entries instead of 2, rejected at parse
  time.
- `warn_duty_out_of_range.cir` — the `Errors` section's "not an error" claim: a duty of 1.4 on
  every step is clamped to 1 and reported **once** as `duty-out-of-range`. Run with `--events`
  and `--fail-on warning`: exit 0, exactly one `warning:` line on stderr carrying the record's
  own message, and exactly one L4 record of severity `warning` with `fields.duty = 1.4` and
  `fields.bound = 1`.
- `warn_duty_at_one.cir` — the reference for the claim that the output is unchanged: the same
  block at a duty of exactly 1. It raises nothing, and its `PWM1` column equals the warned
  run's.

The two range-warning tests share `doc-verify/_range_warning.py` with `doc-verify/pspwm/` and
`doc-verify/table/`.

## Running

```bash
cargo build --release -p general-simulator-cli   # from the repo root, once
python3 doc-verify/pwm/test_pwm.py
```
