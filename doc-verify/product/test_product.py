"""Unit tests for the Product component-reference entry -- see README.md for what each proves.
One function per documented behavior (an Example, or an Errors claim), matching the doc
comment on BlockKind::Product in general-mna/src/block_graph.rs 1:1.

Run standalone:  python3 doc-verify/product/test_product.py
Run via pytest:  python3 -m pytest doc-verify/product
"""
import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import _lib  # noqa: E402


def test_example_product_of_three_inputs():
    """## Example: P = 2 * 3 * 4 = 24, every step."""
    _, stdout, _ = _lib.run_transient(HERE / "example.cir", tfinal=1e-3, dt=1e-4)
    rows = _lib.parse_csv(stdout)
    assert rows, "expected at least one output row"
    for r in rows:
        assert r["P"] == 24.0


def test_mixed_scalar_vector_inputs_rejected():
    """## Errors: one Scalar and one Vector input -> "VectorSignalNotSupported: block `...` was handed a vector signal, and it only reads scalars",
    at evaluation time (the same all-or-nothing rule as Sum)."""
    code, stderr, diagnostics = _lib.run_transient_failing_with_diagnostics(
        HERE / "error_mixed.cir", tfinal=1e-4, dt=1e-5
    )
    assert code != 0
    _lib.assert_vector_not_supported(stderr, "BAD", diagnostics)


def test_vector_length_mismatch_rejected():
    """## Errors: Vector inputs of lengths 2 and 3 -> "VectorSignalSizeMismatch: block `...` was handed a vector signal of the wrong length -- expected: 2, got: 3",
    at evaluation time."""
    code, stderr, diagnostics = _lib.run_transient_failing_with_diagnostics(
        HERE / "error_length.cir", tfinal=1e-4, dt=1e-5
    )
    assert code != 0
    _lib.assert_vector_size_mismatch(stderr, "BAD", 2, 3, diagnostics)


if __name__ == "__main__":
    _lib.run_all(sys.modules[__name__])
