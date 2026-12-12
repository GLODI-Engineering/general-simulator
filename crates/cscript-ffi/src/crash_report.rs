//! A fatal signal raised inside a C-script library names the block it came from (#272).
//!
//! A `cscript` library is arbitrary native code running in this process. When it dereferences a
//! null pointer, the kernel sends `SIGSEGV` and the process dies with status 139 and an empty
//! stderr: nothing says that user code was running, which block, or when. That is the one
//! failure of a code block the engine could not report, because it cannot be caught and turned
//! into an error -- the process state after a wild write is not trustworthy enough to continue.
//!
//! What it can do is say one line before it dies. Every call into a library goes through
//! [`InFlight::enter`], which records, in plain atomics, which block and which entry point is
//! running; the transient loop records the step and the instant with [`set_step`]. A handler for
//! `SIGSEGV`, `SIGBUS`, `SIGFPE` and `SIGILL`, installed the first time a library is loaded,
//! writes that record to stderr when the signal arrives during such a call, then restores the
//! handler that was there before and returns. The fault then happens again under the previous
//! handler, so the process ends exactly as it would have (status 139 for `SIGSEGV`), and Rust's
//! own stack-overflow report still works for a fault that is not in a library.
//!
//! The handler allocates nothing and takes no lock: it formats into a stack buffer and calls
//! `write(2)`. A fault outside any library call writes nothing.
//!
//! Unix only. On Windows a fault in a DLL still ends the process with no line; a vectored
//! exception handler would be the equivalent, and is not written yet.

use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};

static LABEL_PTR: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static LABEL_LEN: AtomicUsize = AtomicUsize::new(0);
static ENTRY_PTR: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static ENTRY_LEN: AtomicUsize = AtomicUsize::new(0);
/// `f64` bits of the instant being solved; NaN until the transient loop says.
static TIME_BITS: AtomicU64 = AtomicU64::new(0x7ff8_0000_0000_0000);
/// The step being solved; `u64::MAX` until the transient loop says.
static STEP: AtomicU64 = AtomicU64::new(u64::MAX);

/// Records the step and the instant now being solved, for the line a crash writes. Called by
/// the transient loop before it evaluates the blocks of each step (and each adaptive trial).
pub fn set_step(step: usize, t: f64) {
    STEP.store(step as u64, Ordering::Relaxed);
    TIME_BITS.store(t.to_bits(), Ordering::Relaxed);
}

/// One call into a library, in flight for as long as this value lives. Restores the record
/// that was there before on drop, so a nested call (none exists today) would not erase it.
pub(crate) struct InFlight {
    prev: (*mut u8, usize, *mut u8, usize),
}

impl InFlight {
    /// `label` is what the crash line calls the block (its name and library); it must outlive
    /// the call, which it does: it is a field of the instance making the call.
    pub(crate) fn enter(label: &str, entry: &'static str) -> InFlight {
        install();
        let prev = (
            LABEL_PTR.load(Ordering::Relaxed),
            LABEL_LEN.load(Ordering::Relaxed),
            ENTRY_PTR.load(Ordering::Relaxed),
            ENTRY_LEN.load(Ordering::Relaxed),
        );
        // Lengths last on entry and first on exit, so the handler never sees a length paired
        // with a pointer it does not belong to: a zero `ENTRY_LEN` means "no call".
        LABEL_PTR.store(label.as_ptr() as *mut u8, Ordering::Relaxed);
        ENTRY_PTR.store(entry.as_ptr() as *mut u8, Ordering::Relaxed);
        LABEL_LEN.store(label.len(), Ordering::Relaxed);
        ENTRY_LEN.store(entry.len(), Ordering::SeqCst);
        InFlight { prev }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let (lp, ll, ep, el) = self.prev;
        ENTRY_LEN.store(0, Ordering::SeqCst);
        LABEL_LEN.store(0, Ordering::Relaxed);
        LABEL_PTR.store(lp, Ordering::Relaxed);
        ENTRY_PTR.store(ep, Ordering::Relaxed);
        LABEL_LEN.store(ll, Ordering::Relaxed);
        ENTRY_LEN.store(el, Ordering::SeqCst);
    }
}

/// The line the handler writes, built without allocating. Exposed to the crate's tests so the
/// wording is pinned without raising a signal.
pub(crate) fn render(
    buf: &mut [u8],
    signal: &str,
    meaning: &str,
    label: &str,
    entry: &str,
    t: f64,
    step: u64,
) -> usize {
    use std::fmt::Write;
    struct Cursor<'a> {
        buf: &'a mut [u8],
        len: usize,
    }
    impl Write for Cursor<'_> {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let room = self.buf.len() - self.len;
            let n = s.len().min(room);
            self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
            self.len += n;
            Ok(())
        }
    }
    let mut c = Cursor { buf, len: 0 };
    let _ = write!(
        c,
        "error: the C-script block {label} crashed with {signal} ({meaning}) inside `{entry}`"
    );
    if step != u64::MAX && t.is_finite() {
        let _ = write!(c, ", at t = {t:e} s, step {step}");
    }
    let _ = writeln!(
        c,
        ". The fault is in that library's code; the run cannot continue."
    );
    c.len
}

#[cfg(unix)]
fn install() {
    unix::install();
}

#[cfg(not(unix))]
fn install() {}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::sync::Once;

    const SIGNALS: [(libc::c_int, &str, &str); 4] = [
        (libc::SIGSEGV, "SIGSEGV", "an invalid memory access"),
        (
            libc::SIGBUS,
            "SIGBUS",
            "a misaligned or unmapped memory access",
        ),
        (
            libc::SIGFPE,
            "SIGFPE",
            "an arithmetic fault, such as an integer division by zero",
        ),
        (libc::SIGILL, "SIGILL", "an illegal instruction"),
    ];

    static INSTALL: Once = Once::new();
    // Written once, inside `INSTALL`, before any handler that reads them is installed.
    static mut PREVIOUS: [std::mem::MaybeUninit<libc::sigaction>; 4] =
        [const { std::mem::MaybeUninit::uninit() }; 4];

    pub(super) fn install() {
        INSTALL.call_once(|| {
            for (i, (sig, _, _)) in SIGNALS.iter().enumerate() {
                // SAFETY: plain sigaction calls with valid, zero-initialised structures. The
                // previous action is stored before the new handler can run.
                unsafe {
                    let mut new: libc::sigaction = std::mem::zeroed();
                    new.sa_sigaction = handler as *const () as usize;
                    new.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                    libc::sigemptyset(&mut new.sa_mask);
                    let slot = &raw mut PREVIOUS[i];
                    if libc::sigaction(*sig, std::ptr::null(), (*slot).as_mut_ptr()) != 0 {
                        continue;
                    }
                    libc::sigaction(*sig, &new, std::ptr::null_mut());
                }
            }
        });
    }

    extern "C" fn handler(sig: libc::c_int, info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {
        let Some(i) = SIGNALS.iter().position(|(s, _, _)| *s == sig) else {
            return;
        };
        let entry_len = ENTRY_LEN.load(Ordering::SeqCst);
        if entry_len != 0 {
            let label_len = LABEL_LEN.load(Ordering::Relaxed);
            // SAFETY: the pointers were stored from live `&str`s whose owners are on the stack
            // of the faulting call, which has not returned.
            let (label, entry) = unsafe {
                (
                    std::str::from_utf8_unchecked(std::slice::from_raw_parts(
                        LABEL_PTR.load(Ordering::Relaxed),
                        label_len,
                    )),
                    std::str::from_utf8_unchecked(std::slice::from_raw_parts(
                        ENTRY_PTR.load(Ordering::Relaxed),
                        entry_len,
                    )),
                )
            };
            let mut buf = [0u8; 1024];
            let n = render(
                &mut buf,
                SIGNALS[i].1,
                SIGNALS[i].2,
                label,
                entry,
                f64::from_bits(TIME_BITS.load(Ordering::Relaxed)),
                STEP.load(Ordering::Relaxed),
            );
            // SAFETY: write(2) is async-signal-safe; a short write is acceptable.
            unsafe {
                libc::write(2, buf.as_ptr().cast(), n);
            }
        }
        // Hand the signal back to whoever had it: the fault re-occurs on return and is handled
        // as it would have been without this crate. A signal sent with kill(2) does not
        // re-occur, so it is raised again.
        // SAFETY: restoring an action saved by `install`; raise(3) is async-signal-safe.
        unsafe {
            // MaybeUninit<T> is repr(transparent) over T.
            let previous = (&raw const PREVIOUS[i]).cast::<libc::sigaction>();
            libc::sigaction(sig, previous, std::ptr::null_mut());
            if !info.is_null() && (*info).si_code <= 0 {
                libc::raise(sig);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_names_the_block_the_entry_point_the_instant_and_the_step() {
        let mut buf = [0u8; 1024];
        let n = render(
            &mut buf,
            "SIGSEGV",
            "an invalid memory access",
            "`CTL` (./seg)",
            "cscript_output",
            1e-6,
            0,
        );
        assert_eq!(
            std::str::from_utf8(&buf[..n]).unwrap(),
            "error: the C-script block `CTL` (./seg) crashed with SIGSEGV (an invalid memory \
             access) inside `cscript_output`, at t = 1e-6 s, step 0. The fault is in that \
             library's code; the run cannot continue.\n"
        );
    }

    #[test]
    fn outside_a_run_the_line_leaves_out_the_instant() {
        let mut buf = [0u8; 1024];
        let n = render(
            &mut buf,
            "SIGFPE",
            "x",
            "`B` (lib)",
            "cscript_start",
            f64::NAN,
            u64::MAX,
        );
        assert!(!std::str::from_utf8(&buf[..n]).unwrap().contains("step"));
    }

    #[test]
    fn a_long_label_is_cut_rather_than_overflowing() {
        let mut buf = [0u8; 64];
        let label = "x".repeat(500);
        let n = render(&mut buf, "SIGSEGV", "m", &label, "cscript_output", 0.0, 1);
        assert_eq!(n, 64);
    }

    #[test]
    fn leaving_a_call_clears_the_record() {
        let label = String::from("`B` (lib)");
        {
            let _g = InFlight::enter(&label, "cscript_output");
            assert_eq!(ENTRY_LEN.load(Ordering::SeqCst), "cscript_output".len());
        }
        assert_eq!(ENTRY_LEN.load(Ordering::SeqCst), 0);
    }
}
