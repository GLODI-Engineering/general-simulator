"""err1/err2/error(l1/l2/infnorm) coverage. See fixtures/err.cir's own header comment for the
hand-derivation of every value asserted here.

The fixture carries two err1/err2 pairs, and the second one is not redundant. On the first
(RAMP/REF) the measured signal is always exactly twice the comparison, so every term is the same
+0.5 and the RMS, the mean of the terms and the mean of their magnitudes all coincide: that pair
pins the arithmetic but cannot tell ERR2's definition (the mean of the magnitudes) from a mean of
the signed terms. The second pair (SWING/HALF) crosses zero at the midpoint of the sample grid, so
its terms are +0.5 and -0.5 in exactly equal numbers: ERR2 is still 0.5, while a mean of the signed
terms would be exactly 0. That is the bug gs-waveform-measurements#9 fixed in the crate and
gsim-tools#67 reports in the Python port, and this is where the engine proves it does not have it.
"""
import sys
import pathlib

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from _lib import run_measure, parse_measurements, assert_close  # noqa: E402


def test_err_measurements():
    _, _, stderr = run_measure("err.cir", tfinal=10, dt=0.01)
    m = parse_measurements(stderr)
    assert_close(m["MEAS_ERR1"], 0.5, 1e-6, "err1")
    assert_close(m["MEAS_ERR2"], 0.5, 1e-6, "err2")
    assert_close(m["MEAS_L1"], 3.0, 1e-6, "error norm=l1")
    assert_close(m["MEAS_L2"], 3.0, 1e-6, "error norm=l2")
    assert_close(m["MEAS_INF"], 3.0, 1e-6, "error norm=infnorm")


def test_err_terms_of_both_signs():
    """ERR1 and ERR2 on a pair whose terms are +0.5 and -0.5, where a signed mean gives 0.

    The tolerance is the same 1e-6 as above and the asserted value is the same 0.5, so the only
    thing this test adds is the sign mixture -- which is exactly what the other pair cannot supply.
    A signed mean fails it by 0.5, not by a tolerance.
    """
    _, _, log = run_measure("err.cir", tfinal=10, dt=0.01)
    m = parse_measurements(log)
    assert_close(m["MEAS_ERR1_SIGNS"], 0.5, 1e-6, "err1, terms of both signs")
    assert_close(m["MEAS_ERR2_SIGNS"], 0.5, 1e-6, "err2, terms of both signs")
    # ERR2 is a mean of magnitudes, so it has a sign of its own to check: on an unequal split the
    # signed mean this guards against comes out small and negative rather than a wrong 0.5.
    assert m["MEAS_ERR2_SIGNS"] > 0.0, (
        f"ERR2 is a mean of magnitudes and cannot be negative; got {m['MEAS_ERR2_SIGNS']}"
    )


if __name__ == "__main__":
    test_err_measurements()
    test_err_terms_of_both_signs()
    print("ok")
