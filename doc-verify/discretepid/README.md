# doc-verify/discretepid

Verification fixtures for the `Discrete PID Controller` component reference entry
(`general-mna/src/block_graph.rs`, `BlockKind::DiscretePid`). Run `test_discretepid.py` before
editing that doc comment.

## Files

- `example.cir` — the doc comment's own `## Example`: a discrete PI (`kd=0`), a fixed error
  signal, stepping $0.5 \to 0.525 \to 0.55 \to 0.575 \to 0.6$ at each `ts=0.1` sample hit —
  every increment the same $k_i t_s e = 0.025$, as a PI controller integrating a *constant* error
  must give. The irregular `0.5 -> 0.55 -> 0.575 -> 0.575 -> 0.6` recorded here before #177 was
  the sample-period defect showing through: the hits landed one step after each period boundary,
  so reading the run on its own grid doubled one increment and stalled another.
- `error_unknown_method.cir` — `integration_method=euler` (not one of `forward`/`backward`/
  `trapezoidal`), rejected at parse time (the `## Errors` claim).
- `ic_example.cir` — `ic=0.6` with zero error: the output holds $0.6$.
- `error_ic_without_integrator.cir` — `ic=` with `ki=0`, rejected at parse time.

## Running

```bash
cargo build --release -p general-simulator-cli   # from the repo root, once
python3 doc-verify/discretepid/test_discretepid.py
```
