# doc-verify/table

Verification fixtures for the `Table` component reference entry
(`general-mna/src/block_graph.rs`, `BlockKind::Table`). Run `test_table.py` before editing that
doc comment — see the `write-component-doc` skill's "Testing Examples and Errors against a
real run" section for why this is mandatory, not optional.

## Files

- `example.cir` — the doc comment's own `## Example` netlist, verbatim: linear interpolation
  through `[[0,0],[1,10],[2,10],[3,0]]` including a flat segment, plus clamping (not
  extrapolating) outside the breakpoint range. Run to $t = 4$ at $\Delta t = 0.5$, its read at
  $x = 3.5$ is past the last point, so it also prints one `table-input-out-of-range` warning
  and exits 0. That is kept on purpose — the hold is what the example shows — and the test
  asserts the one warning line, so the example and its warning cannot drift apart unnoticed.
- `error_bad_row.cir` — `points=[[0,0],[1]]`, a row that is not a 2-element `[x,y]` pair (the
  `Errors` section's pair claim). Expected to fail with
  `each entry must be a 2-element '[x,y]' list (got '[1.0]')`.
- `error_empty.cir` — `points=[]` (the `Errors` section's empty-table claim). Expected to
  *panic* (not a clean error — parse time never rejects an empty list): stderr contains
  `table needs at least one point`, exit code nonzero.
- `out_of_order.cir` — a `Parameters` claim: `points=` is sorted ascending by `x` at parse
  time, so declaration order does not matter.
- `warn_input_out_of_range.cir` — the `Errors` section's "not an error" claim: the ramp
  $x = 10^5 t$ reads past the last point $x = 3.5$ from step 3 ($x = 4$) on, and the first such
  read is reported **once** as `table-input-out-of-range`. Run with `--events` and
  `--fail-on warning`: exit 0, exactly one `warning:` line on stderr carrying the record's own
  message, and exactly one L4 record of severity `warning` with `fields.x = 4`,
  `fields.bound = 3.5` and no `fields.index`; `T` holds the last point's $y = 0$ from there on.
- `warn_vector_input_out_of_range.cir` — for a `Vector` input the record also names the
  element: `[1,5,2]` against a last point $x = 3$ gives `fields.x = 5`, `fields.bound = 3` and
  `fields.index = 1`.

The range-warning tests share `doc-verify/_range_warning.py` with `doc-verify/pwm/` and
`doc-verify/pspwm/`.

`points=` shares the rest of its parser with `kind=pwc`/`kind=pwl`: the Python-list
requirement (`field 'points' must be a Python-style list, ...`) is verified in
`doc-verify/pwc/`. A missing `points=`/`in=` is the generic `missing field '<key>'` error
shared by every `kind=` block (documented once on `BlockInstance`), so it has no dedicated
fixture here.

## Running

```bash
cargo build --release -p general-simulator-cli   # from the repo root, once
python3 doc-verify/table/test_table.py
```
