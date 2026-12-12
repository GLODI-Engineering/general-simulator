//! Loads a user-supplied, precompiled shared library (`.so`/`.dylib`/`.dll`) exposing a small C
//! ABI -- two required functions, `cscript_start` and `cscript_output`, plus the optional ones
//! documented below (`cscript_free`, `cscript_clone`, the continuous-state `xc` contract, the
//! discrete `cscript_update`, `cscript_arity` and `cscript_next_sample_hit`) -- and calls into
//! it once per block instance per transient step — a dynamically-
//! loaded, stateful escape hatch for block behavior no existing `continuous-blocks` block
//! covers, the same role a code-generation/scripting slot plays in other block-diagram
//! simulation tools' own extensibility mechanisms, or an `ngspice` XSPICE codemodel `.cm`
//! plugin (see an internal gotcha note on ngspice XSPICE codemodels needing `MFBINIT` set in
//! the environment, for that already-used pattern).
//!
//! **This crate is the one place in this workspace where calling into arbitrary native code is
//! deliberately allowed.** Loading a shared library and calling into it is unsafe by
//! construction: the code runs in-process with this program's own privileges, can corrupt
//! memory, crash the process, or do anything a normal native program can do. That is an
//! accepted, bounded risk of this specific opt-in feature (a user explicitly names a `.so` file
//! in their own netlist), not something this crate tries to sandbox away — no different in kind
//! from the XSPICE codemodel pattern already used elsewhere in this same project.
//!
//! ## The C-side contract
//!
//! A block's shared library must export:
//!
//! ```c
//! // Called once, when this block instance is created. Return an opaque instance-state
//! // pointer (typically malloc'd), or NULL if this block instance carries no state at all.
//! void *cscript_start(void);
//!
//! // Called once per resolved transient step. `state` is whatever cscript_start() returned
//! // for this instance (NULL if none); `in`/`in_len` is this step's input vector, in the
//! // netlist's own declared order; `dt` is this step's size (seconds) -- needed for any block
//! // that integrates over time, e.g. `state->integral += error * dt`, the same explicit-Euler
//! // update every other stateful block in this project already uses; `out`/`out_len` is the
//! // output vector to fill.
//! void cscript_output(void *state, const double *in, int in_len, double dt, double *out, int out_len);
//!
//! // Optional. Called once when this block instance is dropped. Free anything
//! // cscript_start() allocated. If the symbol is absent, `state` is simply leaked -- harmless
//! // for a short-lived CLI run, but real cleanup is provided for any longer-lived host.
//! void cscript_free(void *state);
//!
//! // Optional. Return a deep copy of `state` (independent memory: mutating the copy through
//! // future cscript_output() calls must never affect the original, and vice versa). Only
//! // needed to use this block under general-simulator's adaptive step-size control, which retries a
//! // rejected trial step from an independent copy of every block's state -- see "Adaptive
//! // step-size control and instance cloning" below.
//! void *cscript_clone(void *state);
//! ```
//!
//! ## The optional continuous-state (`xc`) contract
//!
//! A block declaring `xc_count > 0` in its netlist line owns a continuous-state vector the
//! *solver itself* numerically integrates (RK4, one independent integration per block, the
//! same convention [`continuous_blocks::StateSpace::rk4_step`] uses for every other dynamic
//! block in this workspace) -- as opposed to the plain `void *state` blob above, which is
//! never touched by anything but the block's own C code. This is a pure vector-field
//! evaluation the solver calls, not something the block's own `cscript_output` hand-integrates
//! itself (a block that wants to manage its own state by hand, e.g. a hand-rolled `dv/dt` Euler
//! estimate, remains exactly as correct as before this contract existed -- this new contract is
//! specifically for state the solver should own instead).
//!
//! Such a block exports **two more** functions *instead of* `cscript_output` (never both --
//! [`CScriptRegistry::instantiate_xc`] requires exactly these two, [`CScriptRegistry::instantiate`]
//! requires plain `cscript_output`; a library is meant to implement one contract or the other):
//!
//! ```c
//! // Pure vector-field evaluation: dxc/dt = f(t, u, xc, xd). Must not
//! // mutate `state`, `in`, or `xc` -- called up to four times per accepted step (RK4's own
//! // k1..k4 stages), including from now-discarded trial steps under adaptive stepping (see
//! // "Adaptive step-size control and instance cloning" below -- the same "a rejected trial's
//! // mutation never survives" guarantee applies here, so this restriction is about correctness
//! // of a single RK4 step's own math, not about adaptive-step safety).
//! void cscript_derivative(void *state, const double *in, int in_len,
//!                         const double *xc, int xc_len, double *xc_dot, int xc_dot_len);
//!
//! // Used instead of cscript_output. Identical role, with read access to this step's own
//! // already-RK4-integrated xc (the *new*, post-step continuous state -- matching every other
//! // dynamic block's own "step state, then compute output from the new state" convention). May
//! // still mutate `state` for its own xd/bookkeeping purposes, exactly like plain
//! // cscript_output.
//! void cscript_output_xc(void *state, const double *in, int in_len, double dt,
//!                        const double *xc, int xc_len, double *out, int out_len);
//! ```
//!
//! `xc` itself lives in `dae-runtime`'s own `BlockState`, not inside the opaque `void *state`
//! blob -- the one place this contract breaks the "everything is opaque to Rust" rule, and
//! deliberately so: the solver's own RK4 stepper needs to do ordinary vector arithmetic on it
//! between stages, which an opaque C-managed blob could never allow. `cscript_start`/
//! `cscript_free`/`cscript_clone` are unaffected either way -- `xc`'s own initial value is
//! always the zero vector (matching every other dynamic block's own "starts at rest"
//! convention), and cloning it is a plain `Vec<f64>` clone, needing no C-side involvement at
//! all.
//!
//! ## The optional discrete-state update function
//!
//! `cscript_output`/`cscript_output_xc` are permitted to mutate `state` themselves (documented
//! above) -- fine for the common case, but it conflates two different things: computing this
//! step's output from the block's current state, and committing that state forward to the next
//! step. Some block-diagram tools' own code-block feature keeps these deliberately separate (an
//! output function that's expected to be side-effect-free, plus a dedicated update function
//! that's the only place discrete state actually advances) -- `cscript` now offers the same
//! split, as an **entirely optional** third function:
//!
//! ```c
//! // Optional. Called once per resolved (or per-sample-period, under ts=) step, immediately
//! // after cscript_output/cscript_output_xc for that same call -- the dedicated place to
//! // commit `state`'s own discrete bookkeeping forward to the next step, instead of doing it
//! // inside the output function itself. `xc` is this step's own already-integrated continuous
//! // state (`xc_len == 0` for a block with `xc_count == 0`, exactly like every other xc-aware
//! // parameter in this contract). If this symbol is absent, a cscript block is expected to
//! // keep updating `state` directly inside cscript_output/cscript_output_xc, exactly as before
//! // this function existed -- nothing about the existing contract changes if you never add
//! // this.
//! void cscript_update(void *state, const double *in, int in_len, double dt,
//!                      const double *xc, int xc_len);
//! ```
//!
//! ## The optional block-controlled sample time
//!
//! A `cscript` block's own `ts=`/`freq=` fixes a period at netlist-parse time — the right
//! choice for a controller running at a genuinely fixed rate. Some blocks instead know their
//! own *next* execution time only at runtime (a modulator whose next switching instant depends
//! on a live computation, an event-driven controller that only needs to re-run when something
//! crosses a threshold). `ts=variable` in the netlist selects this mode, and **requires** the
//! library to export one more function (checked once, up front, the same "checked once, up
//! front" discipline `cscript_clone`'s own adaptive-stepping requirement already uses):
//!
//! ```c
//! // Required when this block declares ts=variable (never called otherwise). Called
//! // immediately after cscript_output/cscript_output_xc on every step this block actually
//! // ran. Returns the number of seconds, *relative to this call*, until this block should
//! // next be executed -- not an absolute time, consistent with every other cscript function
//! // never seeing absolute time either. Must return a value > 0; dae-runtime holds this
//! // block's last output constant (zero-order hold) for that many seconds, then calls
//! // cscript_output/cscript_output_xc again and asks for the next interval once more.
//! double cscript_next_sample_hit(void *state, const double *in, int in_len,
//!                                 const double *xc, int xc_len);
//! ```
//!
//! Unlike the discrete-state update function above, this one is genuinely required once opted
//! into via `ts=variable` — a missing symbol is a load-time error
//! (`CScriptError::MissingSymbol`), not a silent no-op, since there would otherwise be no way
//! to ever know when to run the block at all.
//!
//! ## The optional checkpoint state contract
//!
//! `dae-runtime`'s checkpoint/resume writes every block's state to a file and reads it back
//! later, possibly in another process. The opaque `void *state` is the one thing it cannot
//! reach on its own — only the author's own C code knows the layout — so a library opts in by
//! exporting **all three** of:
//!
//! ```c
//! // How many bytes cscript_state_write() will produce for this state. Called with the same
//! // `state` pointer cscript_start()/cscript_clone()/cscript_state_read() returned (NULL for a
//! // block that keeps no state -- return 0 in that case).
//! size_t cscript_state_size(const void *state);
//!
//! // Serialize `state` into `out`, which has exactly cscript_state_size(state) bytes of room.
//! // Never called when that size is 0. Write every value the block needs to continue
//! // *bit-identically*: a memcpy of a plain-old-data struct is the usual implementation; a
//! // struct holding pointers must serialize what they point at, not the addresses.
//! void cscript_state_write(const void *state, uint8_t *out);
//!
//! // The inverse: build a fresh, independently owned state object from `len` bytes written
//! // by cscript_state_write() (possibly by another process), and return it. The instance's
//! // previous state is released through cscript_free() (if exported) once this returns.
//! void *cscript_state_read(const uint8_t *in, size_t len);
//! ```
//!
//! The three are all-or-nothing: exporting none keeps today's behaviour (a run that asks for
//! a checkpoint is refused at the first snapshot, naming the block; a run that does not is
//! unaffected), and exporting only some is a load-time [`CScriptError::MissingSymbol`] naming
//! the absent one — a library half-way through adopting the contract would otherwise look
//! exactly like one that never started. [`CScriptInstance::supports_state_io`] is the
//! up-front check, [`CScriptInstance::state_bytes`]/[`CScriptInstance::restore_state`] the two
//! halves. `xc` needs nothing from this contract: it is a plain `Vec<f64>` on the Rust side.
//!
//! ## Adaptive step-size control and instance cloning
//!
//! general-simulator's adaptive step-size control retries a rejected trial step from scratch: every
//! block's state is cloned before the trial, the trial runs against the clone, and if rejected
//! the clone is discarded and a fresh one is taken for the next, smaller attempt -- never
//! mutating the real, confirmed state until a trial is actually accepted. That is exactly
//! correct for plain Rust block state (a `Vec<f64>` clone is a real, independent copy), but a
//! [`CScriptInstance`]'s state is an opaque pointer this crate never reads through, so it cannot
//! generically deep-copy it -- only the user's own C code knows its own layout. [`Clone`] for
//! [`CScriptInstance`] is implemented in terms of `cscript_clone` for exactly this reason, and
//! **panics** if the library didn't export it. In practice this should never fire: check
//! [`CScriptInstance::supports_clone`] once, up front, and refuse adaptive step-size control
//! for a netlist containing a `cscript` block whose library doesn't support it, the same way
//! `dae-runtime` already does before entering its own adaptive loop.
//!
//! Everything else in the user's `.c` file — includes, `#define`s, `typedef`s, file-scope
//! `static` helper functions and variables the user wants visible to all three of the functions
//! above for one translation unit — needs no special support from this crate: plain C file
//! scope already provides exactly that. The user compiles their own `.c` file into a shared
//! library themselves (e.g. `cc -shared -fPIC -o my_block.so my_block.c`); this crate never
//! invokes a compiler.
//!
//! ## The optional arity declaration
//!
//! `in_len`/`out_len` are whatever the netlist declared for this block. If the `.c` file was
//! written for a different number, nothing here notices: the block indexes a buffer sized by
//! the netlist against the size it expected, which is an out-of-bounds read or write, not a
//! failed run. A wrong answer at best, memory corruption at worst, and in neither case a
//! message naming the block.
//!
//! A library can close that by saying what it was built for:
//!
//! ```c
//! // Optional. Write the counts this block expects and return 0. Return non-zero to decline,
//! // which is treated exactly like not exporting the symbol at all.
//! int cscript_arity(int *in_len, int *out_len) {
//!     *in_len = 2;
//!     *out_len = 1;
//!     return 0;
//! }
//! ```
//!
//! When present, `dae-runtime` compares it against the netlist before the first step and
//! refuses a disagreement with `DaeError::CScriptArityMismatch`, naming the block and both
//! counts. This crate only resolves and calls the symbol — see
//! [`CScriptInstance::declared_arity`] — because nothing here knows what a netlist is.
//!
//! A negative value means "not declaring this side", so a block that genuinely takes any
//! number of inputs can still pin its output count:
//!
//! ```c
//! int cscript_arity(int *in_len, int *out_len) {
//!     *in_len = -1;   // any number
//!     *out_len = 1;
//!     return 0;
//! }
//! ```
//!
//! The symbol is optional on purpose. Every library written before it existed keeps loading and
//! running unchanged, with the old "documented, not enforced" behaviour — the check is
//! something a library opts into, not a new requirement.
//!
//! ## A C block has no runtime error channel, and will not get one
//!
//! `cscript_output` returns `void`. There is no way for a block to report that something went
//! wrong, let alone *where*, and that is a property of this ABI rather than an oversight worth
//! filing: adding a return code would change the call signature every existing block declares,
//! which is the one thing in this contract that cannot be changed compatibly.
//!
//! So a C block's failures divide into three, and only one of them has a position:
//!
//! - **Build** failures have a file, a line and a column, and they belong to whoever ran the
//!   compiler. Nothing here ever invokes one.
//! - **Load** failures -- a missing library, a missing symbol, an arity disagreement -- name the
//!   library and the block. That is the whole of what is knowable, and it is what
//!   [`CScriptError`] carries.
//! - **Runtime** failures are invisible. A block that computes a wrong number reports success;
//!   a block that dereferences a null pointer takes the process with it. The protections that do
//!   exist are up front: `cscript_arity` (checked against the netlist before the first step) and
//!   the non-finite-output check in `dae-runtime`.
//!
//! `dae_runtime::DaeError::code_location` therefore returns `None` for every C-block failure,
//! deliberately, rather than pointing a diagnostic at line 1 of a file nobody read.
//!
//! ## Multi-instance state
//!
//! Two block instances naming the *same* `lib=` path share one loaded image (`dlopen` on most
//! platforms de-duplicates repeat loads of the same path — see [`CScriptLibrary::load`]), but
//! each instance gets its *own* `cscript_start()` call and its own returned state pointer, so
//! per-instance state (e.g. an integrator's accumulator) is never accidentally shared between
//! two uses of the same block in one netlist. [`CScriptRegistry`] caches loaded libraries by
//! path for exactly this reason: cheap repeat instantiation, without repeat `dlopen`.

use std::collections::BTreeMap;
use std::ffi::{c_char, c_int, c_uint, c_void};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use libloading::{Library, Symbol};

pub mod crash_report;
use crash_report::InFlight;

type StartFn = unsafe extern "C" fn() -> *mut c_void;
/// `cscript_set_host` — optional, called once per library before any instance exists (#65).
type SetHostFn = unsafe extern "C" fn(*const HostTable);
type OutputFn = unsafe extern "C" fn(
    state: *mut c_void,
    input: *const f64,
    in_len: i32,
    dt: f64,
    output: *mut f64,
    out_len: i32,
);
type FreeFn = unsafe extern "C" fn(state: *mut c_void);
type CloneFn = unsafe extern "C" fn(state: *mut c_void) -> *mut c_void;
type DerivativeFn = unsafe extern "C" fn(
    state: *mut c_void,
    input: *const f64,
    in_len: i32,
    xc: *const f64,
    xc_len: i32,
    xc_dot: *mut f64,
    xc_dot_len: i32,
);
type OutputXcFn = unsafe extern "C" fn(
    state: *mut c_void,
    input: *const f64,
    in_len: i32,
    dt: f64,
    xc: *const f64,
    xc_len: i32,
    output: *mut f64,
    out_len: i32,
);
type UpdateFn = unsafe extern "C" fn(
    state: *mut c_void,
    input: *const f64,
    in_len: i32,
    dt: f64,
    xc: *const f64,
    xc_len: i32,
);
type NextSampleHitFn = unsafe extern "C" fn(
    state: *mut c_void,
    input: *const f64,
    in_len: i32,
    xc: *const f64,
    xc_len: i32,
) -> f64;
/// `int cscript_arity(int *in_len, int *out_len)` — optional, see the module doc comment,
/// "The optional arity declaration." Returns 0 to declare, non-zero to decline.
type ArityFn = unsafe extern "C" fn(in_len: *mut i32, out_len: *mut i32) -> i32;
type StateSizeFn = unsafe extern "C" fn(state: *const c_void) -> usize;
type StateWriteFn = unsafe extern "C" fn(state: *const c_void, out: *mut u8);
type StateReadFn = unsafe extern "C" fn(input: *const u8, len: usize) -> *mut c_void;

/// The three symbols of the checkpoint state contract, resolved together — see the module doc
/// comment, "The optional checkpoint state contract." Held as one `Option<StateIo>` on the
/// library so "partially exported" cannot be represented at all past load time.
#[derive(Clone, Copy)]
struct StateIo {
    size: StateSizeFn,
    write: StateWriteFn,
    read: StateReadFn,
}

/// What a library says about its own input and output counts.
///
/// Returned by [`CScriptInstance::declared_arity`]. A side is `None` when the library wrote a
/// negative value for it, which means "I am not declaring this one" — a block genuinely
/// variadic on one side can still pin the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeclaredArity {
    pub inputs: Option<usize>,
    pub outputs: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CScriptError {
    Load {
        path: PathBuf,
        message: String,
    },
    MissingSymbol {
        path: PathBuf,
        symbol: &'static str,
        message: String,
    },
    /// A `lib=` with no library suffix is a *stem*, and none of the platform library names it
    /// resolves to could be loaded -- see [`library_candidates`].
    ///
    /// Separate from [`Self::Load`] because the two are different questions: `Load` is "this
    /// one file would not load, and here is the loader's reason", and this is "I looked for
    /// these names and none of them was there". A user shown only the last failure would think
    /// the others were never tried.
    LoadNoCandidate {
        declared: PathBuf,
        /// Each candidate path and the loader's own reason for refusing it, in the order tried.
        attempts: Vec<(PathBuf, String)>,
    },
    /// [`CScriptInstance::state_bytes`]/[`CScriptInstance::restore_state`] were called on an
    /// instance whose library exports none of the checkpoint state contract's three symbols —
    /// check [`CScriptInstance::supports_state_io`] first.
    StateContractNotExported {
        path: PathBuf,
    },
}

impl std::fmt::Display for CScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CScriptError::Load { path, message } => {
                write!(
                    f,
                    "failed to load C-script library {}: {message}",
                    path.display()
                )
            }
            CScriptError::MissingSymbol {
                path,
                symbol,
                message,
            } => write!(
                f,
                "C-script library {} is missing required symbol `{symbol}`: {message}",
                path.display()
            ),
            CScriptError::LoadNoCandidate { declared, attempts } => {
                write!(
                    f,
                    "`lib={}` carries no library suffix, so it was taken as a stem and \
                     resolved to this platform's own library names; none of them could be \
                     loaded:",
                    declared.display()
                )?;
                for (candidate, message) in attempts {
                    write!(f, " [{}: {message}]", candidate.display())?;
                }
                Ok(())
            }
            CScriptError::StateContractNotExported { path } => write!(
                f,
                "C-script library {} does not export the checkpoint state contract \
                 (`cscript_state_size`/`cscript_state_write`/`cscript_state_read`)",
                path.display()
            ),
        }
    }
}

impl std::error::Error for CScriptError {}

/// A `libloading::Error` with the platform loader's own words included.
///
/// `libloading::Error`'s `Display` is deliberately terse -- `dlopen failed`, `dlsym failed` --
/// and puts the text `dlerror`/`GetLastError` actually returned in its `source()`. That text is
/// the whole diagnosis: `cannot open shared object file: No such file or directory` (the file is
/// not there, or not on the loader's search path) and `undefined symbol: foo` (the file is
/// there and one of *its* dependencies is not) are different problems with different fixes, and
/// a user shown only `dlopen failed` will go and rebuild a library that is already correct.
fn loader_message(error: &libloading::Error) -> String {
    let mut message = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(inner) = source {
        message.push_str(": ");
        message.push_str(&inner.to_string());
        source = inner.source();
    }
    message
}

/// Which platform's library-naming convention to resolve a `lib=` stem against.
///
/// A parameter rather than a `cfg!` so the candidate list is testable for all three on whatever
/// machine the tests run -- the whole point of this resolution is that a netlist written on one
/// platform loads on the others, and that cannot be asserted from one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryFamily {
    /// Linux and the other ELF platforms: `libfoo.so` / `foo.so`.
    Unix,
    /// macOS: `libfoo.dylib` / `foo.dylib`.
    MacOs,
    /// Windows: `foo.dll` / `libfoo.dll`.
    Windows,
}

impl LibraryFamily {
    /// The family of the platform this binary was built for.
    pub fn host() -> Self {
        if cfg!(target_os = "windows") {
            LibraryFamily::Windows
        } else if cfg!(target_os = "macos") {
            LibraryFamily::MacOs
        } else {
            LibraryFamily::Unix
        }
    }
}

/// Every suffix that already names a shared library, in any of the three families. A `lib=`
/// carrying one of these is a path, not a stem.
const LIBRARY_SUFFIXES: [&str; 3] = ["so", "dylib", "dll"];

/// The paths to try for a `lib=`, in order.
///
/// A `lib=` that already carries a known library suffix is **one candidate: itself**, loaded
/// exactly as written. That is what keeps every existing netlist behaving identically.
///
/// A `lib=` without one is a *stem*, and resolves to `family`'s own library names. Both
/// spellings are tried because both are in real use: `libctrl.so` is what a toolchain writes
/// for `-o libctrl.so`, and `ctrl.so` is what people actually type. The order per family puts
/// the convention that platform's own toolchain produces first.
///
/// Why this matters: a netlist travels -- into version control, into a repository someone else
/// clones, between a Linux workstation and a Windows laptop. Every other parameter in a netlist
/// is platform-neutral. `lib=./ctrl.so` was not, and the symptom on the other machine was a
/// load failure with no hint that the *name* rather than the build was wrong, so a user would
/// go and rebuild a library that was already there under a different extension.
pub fn library_candidates(path: &Path, family: LibraryFamily) -> Vec<PathBuf> {
    let has_library_suffix = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        LIBRARY_SUFFIXES
            .iter()
            .any(|known| e.eq_ignore_ascii_case(known))
    });
    if has_library_suffix {
        return vec![path.to_path_buf()];
    }
    // `file_name`, not `file_stem`: a stem may legitimately contain a dot (`ctrl.v2`), and
    // nothing here should silently truncate at it.
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return vec![path.to_path_buf()];
    };
    let parent = path.parent();
    let spelled = |name: String| -> PathBuf {
        match parent {
            Some(dir) if !dir.as_os_str().is_empty() => dir.join(name),
            // A bare name with no separator stays bare, so the platform loader's own search
            // path still applies to it exactly as before -- see this module's note on
            // `lib=gain.so` never being looked for in the current directory.
            _ => PathBuf::from(name),
        }
    };
    match family {
        LibraryFamily::Unix => vec![
            spelled(format!("lib{name}.so")),
            spelled(format!("{name}.so")),
        ],
        LibraryFamily::MacOs => vec![
            spelled(format!("lib{name}.dylib")),
            spelled(format!("{name}.dylib")),
        ],
        LibraryFamily::Windows => vec![
            spelled(format!("{name}.dll")),
            spelled(format!("lib{name}.dll")),
        ],
    }
}

/// The published C header declaring this crate's whole ABI, as text.
///
/// `include/gsim_cscript.h`, embedded at compile time. Nothing in this crate reads it; it is
/// published so that a front end scaffolding a C block can write the real header beside the
/// source it creates, instead of keeping its own copy of the prototypes. A copy of an ABI that
/// nothing compares is the problem, not the solution: an editor that emits its own `cscript_*`
/// declarations can get one argument's position wrong and still produce correct numbers on
/// x86-64 Linux, where integer/pointer and floating-point arguments come from separate register
/// files -- and crash or read garbage on Windows x64, where the first four arguments are
/// positional regardless of class.
///
/// `tests/published_header.rs` compiles a block against the file and loads it through the real
/// loader, so the header is pinned to the ABI by linking rather than by string matching.
pub fn header() -> &'static str {
    include_str!("../include/gsim_cscript.h")
}

/// One loaded shared library's three FFI entry points. Kept alive for as long as any
/// [`CScriptInstance`] built from it exists (each instance holds an `Arc` to this) — the
/// `Library` must outlive every raw function pointer taken from it.
/// What a loaded library can be shown to be, for a reader who was not there when it was built.
///
/// A `lib=` names a file; nothing in a netlist says what that file was *compiled from* or with
/// which constants (#139). A C block is routinely rebuilt per operating point with `-D` defines
/// derived from the same parameters that generate the netlist, so an artifact on disk belongs
/// to *a* circuit — and a library built last week, on another branch, or at another sweep point
/// is newer than every source and loads cleanly. The run then exits 0 with somebody else's
/// constants inside the block.
///
/// This does not judge. It carries what can be known at load time so that the engine can say
/// it, which is the part no front end's check can be bypassed out of: a caller running the deck
/// from the CLI gets the same evidence as one running it from an editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryProvenance {
    /// The `lib=` as the netlist wrote it.
    pub declared: PathBuf,
    /// The candidate that actually loaded — which is not the same thing for a bare stem.
    pub resolved: PathBuf,
    /// The build record found beside the artifact, verbatim, or `None` when there is none.
    ///
    /// Decision 0009 has a build write `<artifact>.gsim-build.json` carrying the resolved
    /// defines *themselves* rather than a digest, so a mismatch can say which define disagrees
    /// and what each side says. Read as text and not parsed here: this crate has no business
    /// deciding what a well-formed record is, and a record it could not parse is still evidence
    /// worth putting in front of a human.
    pub build_record: Option<String>,
}

pub struct CScriptLibrary {
    // Held only to keep the mapped image alive; never read directly again after `load`.
    _library: Library,
    /// See [`LibraryProvenance`]. Filled at load time, when the resolved candidate is known.
    provenance: LibraryProvenance,
    /// `cscript_set_host`, when the library exports it (#65). Optional like every other symbol
    /// here, so a library written before reporting existed loads exactly as it did.
    set_host: Option<SetHostFn>,
    start: StartFn,
    // `Option`, not required at load time: which of `output` or (`derivative` + `output_xc`)
    // is actually required depends on how this library is instantiated (plain
    // `CScriptRegistry::instantiate` vs. `instantiate_xc`) — see each one's own doc comment.
    // `load` resolves whatever is present; the two `instantiate*` methods enforce the specific
    // combination they each need.
    output: Option<OutputFn>,
    derivative: Option<DerivativeFn>,
    output_xc: Option<OutputXcFn>,
    // Always optional regardless of contract (plain or xc) -- see the module doc comment,
    // "The optional discrete-state update function." Never required by either `instantiate*`
    // method.
    update: Option<UpdateFn>,
    // Always optional, but *required* when this block's netlist line declares `ts=variable` --
    // that requirement is checked by `dae-runtime`, not this crate (which has no notion of the
    // netlist at all), by calling `CScriptInstance::supports_next_sample_hit` once at
    // construction. See the module doc comment, "The optional block-controlled sample time."
    next_sample_hit: Option<NextSampleHitFn>,
    // Always optional. When present, `dae-runtime` checks it against the netlist's own
    // declared input/output counts before the first step -- this crate has no notion of a
    // netlist, so it only resolves and calls the symbol. See the module doc comment, "The
    // optional arity declaration."
    arity: Option<ArityFn>,
    free: Option<FreeFn>,
    clone_state: Option<CloneFn>,
    // The checkpoint state contract, all three or none -- see the module doc comment, "The
    // optional checkpoint state contract." A partial set is refused by `load` itself.
    state_io: Option<StateIo>,
    // Kept for error messages (`CScriptError::StateContractNotExported`).
    path: PathBuf,
}

impl CScriptLibrary {
    /// Loads `path` and resolves `cscript_start` (always required) plus every optional symbol
    /// this crate knows about (`cscript_output`, `cscript_derivative`, `cscript_output_xc`,
    /// `cscript_update`, `cscript_free`, `cscript_clone`, and the
    /// `cscript_state_size`/`cscript_state_write`/`cscript_state_read` triple) — see the module
    /// doc comment for what each one's absence means. Which combination is actually *required*
    /// for a given instantiation is checked separately, by
    /// [`CScriptRegistry::instantiate`]/[`CScriptRegistry::instantiate_xc`] — except the state
    /// triple, which is all-or-nothing and checked here: exporting one or two of the three is
    /// [`CScriptError::MissingSymbol`] naming the first absent one.
    pub fn load(path: &Path) -> Result<Self, CScriptError> {
        // A `lib=` carrying a known library suffix is one candidate -- itself -- so every
        // existing netlist loads exactly as it did. A `lib=` without one is a stem and resolves
        // to this platform's library names, which is what makes a netlist portable between a
        // Linux workstation and a Windows laptop. See `library_candidates`.
        let candidates = library_candidates(path, LibraryFamily::host());
        let mut attempts: Vec<(PathBuf, String)> = Vec::new();
        let mut loaded: Option<Library> = None;
        // Which candidate actually loaded, which is not the same as what the netlist wrote: a
        // bare stem resolves to this platform's own names, so `lib=./ctrl` is `./libctrl.so`
        // here and `ctrl.dll` elsewhere, and a reader of the log needs the file (#139).
        let mut resolved: Option<PathBuf> = None;
        for candidate in &candidates {
            // SAFETY: dlopen-ing and resolving symbols from a user-specified path is exactly
            // the unsafety this crate exists to contain -- see the module doc comment. The
            // caller chose this path deliberately, in their own netlist.
            match unsafe { Library::new(candidate) } {
                Ok(library) => {
                    loaded = Some(library);
                    resolved = Some(candidate.clone());
                    break;
                }
                Err(e) => attempts.push((candidate.clone(), loader_message(&e))),
            }
        }
        let library = match loaded {
            Some(library) => library,
            // One candidate means the netlist named a library outright, so the loader's own
            // reason for refusing *that* file is the whole answer, unchanged from before.
            None if attempts.len() == 1 => {
                let (_, message) = attempts.remove(0);
                return Err(CScriptError::Load {
                    path: path.to_path_buf(),
                    message,
                });
            }
            None => {
                return Err(CScriptError::LoadNoCandidate {
                    declared: path.to_path_buf(),
                    attempts,
                })
            }
        };

        let start: StartFn = unsafe {
            let symbol: Symbol<StartFn> =
                library
                    .get(b"cscript_start\0")
                    .map_err(|e| CScriptError::MissingSymbol {
                        path: path.to_path_buf(),
                        symbol: "cscript_start",
                        message: loader_message(&e),
                    })?;
            *symbol
        };
        let output: Option<OutputFn> = unsafe {
            library
                .get(b"cscript_output\0")
                .ok()
                .map(|symbol: Symbol<OutputFn>| *symbol)
        };
        let derivative: Option<DerivativeFn> = unsafe {
            library
                .get(b"cscript_derivative\0")
                .ok()
                .map(|symbol: Symbol<DerivativeFn>| *symbol)
        };
        let output_xc: Option<OutputXcFn> = unsafe {
            library
                .get(b"cscript_output_xc\0")
                .ok()
                .map(|symbol: Symbol<OutputXcFn>| *symbol)
        };
        let update: Option<UpdateFn> = unsafe {
            library
                .get(b"cscript_update\0")
                .ok()
                .map(|symbol: Symbol<UpdateFn>| *symbol)
        };
        let next_sample_hit: Option<NextSampleHitFn> = unsafe {
            library
                .get(b"cscript_next_sample_hit\0")
                .ok()
                .map(|symbol: Symbol<NextSampleHitFn>| *symbol)
        };
        let arity: Option<ArityFn> = unsafe {
            library
                .get(b"cscript_arity\0")
                .ok()
                .map(|symbol: Symbol<ArityFn>| *symbol)
        };
        let free: Option<FreeFn> = unsafe {
            library
                .get(b"cscript_free\0")
                .ok()
                .map(|symbol: Symbol<FreeFn>| *symbol)
        };
        let clone_state: Option<CloneFn> = unsafe {
            library
                .get(b"cscript_clone\0")
                .ok()
                .map(|symbol: Symbol<CloneFn>| *symbol)
        };
        let state_size: Option<StateSizeFn> = unsafe {
            library
                .get(b"cscript_state_size\0")
                .ok()
                .map(|symbol: Symbol<StateSizeFn>| *symbol)
        };
        let state_write: Option<StateWriteFn> = unsafe {
            library
                .get(b"cscript_state_write\0")
                .ok()
                .map(|symbol: Symbol<StateWriteFn>| *symbol)
        };
        let state_read: Option<StateReadFn> = unsafe {
            library
                .get(b"cscript_state_read\0")
                .ok()
                .map(|symbol: Symbol<StateReadFn>| *symbol)
        };
        let state_io = match (state_size, state_write, state_read) {
            (None, None, None) => None,
            (Some(size), Some(write), Some(read)) => Some(StateIo { size, write, read }),
            (size, write, read) => {
                // A partial set: name the first missing one, so the author sees which of the
                // three to add rather than a generic "checkpointing unsupported" later on.
                let symbol = if size.is_none() {
                    "cscript_state_size"
                } else if write.is_none() {
                    "cscript_state_write"
                } else {
                    debug_assert!(read.is_none());
                    "cscript_state_read"
                };
                return Err(CScriptError::MissingSymbol {
                    path: path.to_path_buf(),
                    symbol,
                    message: "the checkpoint state contract is all-or-nothing: \
                              cscript_state_size, cscript_state_write and cscript_state_read \
                              must all be exported, or none of them"
                        .to_string(),
                });
            }
        };

        let set_host: Option<SetHostFn> = unsafe {
            library
                .get(b"cscript_set_host\0")
                .ok()
                .map(|symbol: Symbol<SetHostFn>| *symbol)
        };

        // The record a build writes beside its artifact (decision 0009): `<artifact>` with
        // `.gsim-build.json` appended, carrying the resolved defines themselves. Missing is the
        // ordinary case -- a hand-compiled library has none -- and is not an error: this says
        // what can be known, and "nothing is known" is an answer a reader can act on.
        let resolved = resolved.unwrap_or_else(|| path.to_path_buf());
        let record_path = {
            let mut name = resolved.clone().into_os_string();
            name.push(".gsim-build.json");
            PathBuf::from(name)
        };
        let build_record = std::fs::read_to_string(&record_path).ok();

        Ok(CScriptLibrary {
            _library: library,
            set_host,
            provenance: LibraryProvenance {
                declared: path.to_path_buf(),
                resolved,
                build_record,
            },
            start,
            output,
            derivative,
            output_xc,
            update,
            next_sample_hit,
            arity,
            free,
            clone_state,
            state_io,
            path: path.to_path_buf(),
        })
    }
}

/// Why `cscript_derivative`/`cscript_output_xc` are required, in the block author's terms (#274).
const XC_CONTRACT: &str = "the block's `xc_count` is above 0, so the library must export \
                           `cscript_derivative` and `cscript_output_xc`; with `xc_count` 0 (the \
                           default) it must export `cscript_output` instead";

/// One block instance's own state, from one call to `cscript_start()` on a shared
/// [`CScriptLibrary`]. `Drop` calls `cscript_free` if the library exported one.
pub struct CScriptInstance {
    library: Arc<CScriptLibrary>,
    state: *mut c_void,
    /// What a crash inside this instance's library calls it (#272): `` `<block>` (<lib>) ``
    /// once [`Self::set_block_name`] has run, `(<lib>)` before. See [`crash_report`].
    label: Box<str>,
}

impl std::fmt::Debug for CScriptInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CScriptInstance")
            .field("state", &self.state)
            .finish()
    }
}

// The state pointer is opaque to us and only ever passed back into the same library's own
// functions, which are the sole thing that dereferences it -- this crate never reads through
// it, so moving the pointer between threads is exactly as safe as moving the shared library
// handle itself. Circuit simulation in this workspace is single-threaded, so this is unused in
// practice, but the type would otherwise fail to be `Send` at all without it.
unsafe impl Send for CScriptInstance {}

impl CScriptInstance {
    fn new(library: Arc<CScriptLibrary>) -> Self {
        // SAFETY: calling into user-supplied native code with no arguments, as documented in
        // the module doc comment's C-side contract.
        let label: Box<str> = format!("library {}", library.path.display()).into();
        let state = {
            let _call = InFlight::enter(&label, "cscript_start");
            unsafe { (library.start)() }
        };
        CScriptInstance {
            library,
            state,
            label,
        }
    }

    /// Names the block this instance belongs to, so that a fatal signal inside one of its
    /// library's functions is reported as that block's (#272). Optional: without it the crash
    /// line names the library only.
    pub fn set_block_name(&mut self, name: &str) {
        self.label = format!("`{name}` ({})", self.library.path.display()).into();
    }

    /// Calls `cscript_output` with this instance's own state, `input` and `dt` as given, and
    /// an `out_len`-length zero-initialized output buffer, returning it filled in.
    ///
    /// # Panics
    /// If this instance's library doesn't export `cscript_output` — unreachable in practice,
    /// since [`CScriptRegistry::instantiate`] (the only way to obtain an instance meant to use
    /// this method) already requires it up front, the same "checked once, up front" discipline
    /// [`Clone`]'s own `cscript_clone` requirement uses.
    pub fn call(&mut self, input: &[f64], dt: f64, out_len: usize) -> Vec<f64> {
        let output_fn = self.library.output.unwrap_or_else(|| {
            panic!(
                "call requires a library loaded via CScriptRegistry::instantiate (which \
                 already requires cscript_output up front — this should be unreachable)"
            )
        });
        let mut output = vec![0.0_f64; out_len];
        // SAFETY: `input`/`output` are valid slices of the declared lengths for the duration
        // of this call; `in_len`/`out_len` are passed through unchanged so the callee can
        // bounds-check itself. Whether the callee actually respects them is the documented,
        // unenforceable part of the C-side contract (see module doc comment).
        let _call = InFlight::enter(&self.label, "cscript_output");
        unsafe {
            output_fn(
                self.state,
                input.as_ptr(),
                input.len() as i32,
                dt,
                output.as_mut_ptr(),
                out_len as i32,
            );
        }
        output
    }

    /// Calls `cscript_output_xc` with this instance's own state, `input`/`dt` as given, `xc` as
    /// this step's own already-integrated continuous-state vector, and an `out_len`-length
    /// zero-initialized output buffer, returning it filled in — the `xc`-owning counterpart to
    /// [`Self::call`]. See the module doc comment, "The optional continuous-state (`xc`)
    /// contract."
    ///
    /// # Panics
    /// If this instance's library doesn't export `cscript_output_xc` — unreachable in
    /// practice, since [`CScriptRegistry::instantiate_xc`] already requires it up front.
    pub fn call_xc(&mut self, input: &[f64], dt: f64, xc: &[f64], out_len: usize) -> Vec<f64> {
        let output_xc = self.library.output_xc.unwrap_or_else(|| {
            panic!(
                "call_xc requires a library loaded via CScriptRegistry::instantiate_xc (which \
                 already requires cscript_output_xc up front — this should be unreachable)"
            )
        });
        let mut output = vec![0.0_f64; out_len];
        // SAFETY: same reasoning as `call`'s own SAFETY comment, extended to `xc`.
        let _call = InFlight::enter(&self.label, "cscript_output_xc");
        unsafe {
            output_xc(
                self.state,
                input.as_ptr(),
                input.len() as i32,
                dt,
                xc.as_ptr(),
                xc.len() as i32,
                output.as_mut_ptr(),
                out_len as i32,
            );
        }
        output
    }

    /// Calls `cscript_update` with this instance's own state, `input`/`dt`/`xc` as given -- a
    /// no-op if this instance's library didn't export it (see the module doc comment, "The
    /// optional discrete-state update function"). Unlike [`Self::call`]/[`Self::call_xc`], this
    /// is genuinely optional for *both* contracts, so there's no panic path: call it every
    /// step it's due exactly like output, and it simply does nothing if the author never wrote
    /// one.
    pub fn update(&mut self, input: &[f64], dt: f64, xc: &[f64]) {
        let Some(update_fn) = self.library.update else {
            return;
        };
        // SAFETY: same reasoning as `call`'s own SAFETY comment, extended to `xc`.
        let _call = InFlight::enter(&self.label, "cscript_update");
        unsafe {
            update_fn(
                self.state,
                input.as_ptr(),
                input.len() as i32,
                dt,
                xc.as_ptr(),
                xc.len() as i32,
            );
        }
    }

    /// Whether this instance's library exported `cscript_next_sample_hit` — check this once, up
    /// front, when this block's netlist line declares `ts=variable` (see the module doc
    /// comment, "The optional block-controlled sample time") and reject the netlist with a
    /// clear error if not, before ever calling [`Self::next_sample_hit`].
    pub fn supports_next_sample_hit(&self) -> bool {
        self.library.next_sample_hit.is_some()
    }

    /// What this library declares its own arity to be, if it declares one.
    ///
    /// `None` when `cscript_arity` is absent, or present and returns non-zero — a library may
    /// decline, and declining is not an error. `Some` carries each side separately, because a
    /// negative value means "not declaring this one".
    ///
    /// This crate only asks the question. Comparing the answer against a netlist's declared
    /// port counts is `dae-runtime`'s, since nothing here knows what a netlist is.
    pub fn declared_arity(&self) -> Option<DeclaredArity> {
        let arity = self.library.arity?;
        let mut in_len: i32 = -1;
        let mut out_len: i32 = -1;
        // SAFETY: both pointers are to live locals of the right type, and the contract is that
        // the callee writes through them and returns 0, or leaves them alone and returns
        // non-zero. Either way nothing is read back unless it returned 0.
        let _call = InFlight::enter(&self.label, "cscript_arity");
        let status = unsafe { arity(&mut in_len, &mut out_len) };
        if status != 0 {
            return None;
        }
        Some(DeclaredArity {
            inputs: usize::try_from(in_len).ok(),
            outputs: usize::try_from(out_len).ok(),
        })
    }

    /// Calls `cscript_next_sample_hit`, returning the number of seconds (relative to this call)
    /// until this block should next be executed.
    ///
    /// # Panics
    /// If this instance's library doesn't export `cscript_next_sample_hit` — unreachable in
    /// practice, since a caller is expected to check [`Self::supports_next_sample_hit`] once,
    /// up front, before ever using `ts=variable` for this block at all.
    pub fn next_sample_hit(&self, input: &[f64], xc: &[f64]) -> f64 {
        let next_sample_hit_fn = self.library.next_sample_hit.unwrap_or_else(|| {
            panic!(
                "next_sample_hit requires a library that exports cscript_next_sample_hit \
                 (required for ts=variable — this should be unreachable, since that's checked \
                 up front)"
            )
        });
        // SAFETY: same reasoning as `call`'s own SAFETY comment, extended to `xc`.
        let _call = InFlight::enter(&self.label, "cscript_next_sample_hit");
        unsafe {
            next_sample_hit_fn(
                self.state,
                input.as_ptr(),
                input.len() as i32,
                xc.as_ptr(),
                xc.len() as i32,
            )
        }
    }

    /// Evaluates `cscript_derivative` once: given this step's already-resolved inputs and a
    /// candidate continuous-state vector `xc`, returns `dxc/dt`. Takes `&self` rather than
    /// `&mut self` — the C-side contract documents (but, like every other rule in this crate,
    /// cannot enforce) that this call must not mutate `state`, so the Rust type keeps that
    /// intent honest even though the raw pointer underneath is technically mutable.
    ///
    /// # Panics
    /// If this instance's library doesn't export `cscript_derivative` — unreachable in
    /// practice, since [`CScriptRegistry::instantiate_xc`] already requires it up front.
    pub fn derivative(&self, input: &[f64], xc: &[f64]) -> Vec<f64> {
        let derivative_fn = self.library.derivative.unwrap_or_else(|| {
            panic!(
                "derivative requires a library loaded via CScriptRegistry::instantiate_xc \
                 (which already requires cscript_derivative up front — this should be \
                 unreachable)"
            )
        });
        let mut xc_dot = vec![0.0_f64; xc.len()];
        // SAFETY: same reasoning as `call`'s own SAFETY comment, extended to `xc`/`xc_dot`.
        let _call = InFlight::enter(&self.label, "cscript_derivative");
        unsafe {
            derivative_fn(
                self.state,
                input.as_ptr(),
                input.len() as i32,
                xc.as_ptr(),
                xc.len() as i32,
                xc_dot.as_mut_ptr(),
                xc_dot.len() as i32,
            );
        }
        xc_dot
    }

    /// RK4-integrates `xc` forward by `dt`, holding `input` fixed across all four stages — the
    /// same zero-order-hold convention `continuous_blocks::StateSpace::rk4_step` uses for every
    /// other dynamic block in this workspace, so a `cscript` block's own continuous state
    /// integrates exactly like a `Pid`/`StateSpace`/`Pmsm`'s does, not by some separate rule.
    /// Calls [`Self::derivative`] up to four times (`k1..k4`) — see that method's own `#Panics`.
    pub fn rk4_step_xc(&self, xc: &[f64], input: &[f64], dt: f64) -> Vec<f64> {
        let add = |a: &[f64], b: &[f64], scale: f64| -> Vec<f64> {
            a.iter().zip(b).map(|(ai, bi)| ai + scale * bi).collect()
        };
        let k1 = self.derivative(input, xc);
        let k2 = self.derivative(input, &add(xc, &k1, dt / 2.0));
        let k3 = self.derivative(input, &add(xc, &k2, dt / 2.0));
        let k4 = self.derivative(input, &add(xc, &k3, dt));
        (0..xc.len())
            .map(|i| xc[i] + (dt / 6.0) * (k1[i] + 2.0 * k2[i] + 2.0 * k3[i] + k4[i]))
            .collect()
    }

    /// Whether this instance's library exported `cscript_clone` — check this once, up front,
    /// before deciding whether a netlist using this block is eligible for adaptive step-size
    /// control (see the module doc comment, "Adaptive step-size control and instance cloning").
    pub fn supports_clone(&self) -> bool {
        self.library.clone_state.is_some()
    }

    /// A real, independent deep copy of this instance's state via `cscript_clone`, or `None`
    /// if the library didn't export it. Prefer this over [`Clone::clone`] wherever a missing
    /// `cscript_clone` should be handled as an ordinary error rather than a panic.
    pub fn try_clone(&self) -> Option<CScriptInstance> {
        let clone_fn = self.library.clone_state?;
        // SAFETY: `self.state` was returned by this same library's own `cscript_start` (or a
        // prior `cscript_clone`); the callee is expected to return an independent copy, per
        // the C-side contract documented in the module doc comment.
        let _call = InFlight::enter(&self.label, "cscript_clone");
        let state = unsafe { clone_fn(self.state) };
        Some(CScriptInstance {
            library: self.library.clone(),
            state,
            label: self.label.clone(),
        })
    }

    /// Whether this instance's library exported the
    /// `cscript_state_size`/`cscript_state_write`/`cscript_state_read` triple — check this once,
    /// up front, before deciding whether a run containing this block can be checkpointed (see
    /// the module doc comment, "The optional checkpoint state contract"). A library exporting
    /// none of the three is the "no" case; a partial set never loads at all.
    pub fn supports_state_io(&self) -> bool {
        self.library.state_io.is_some()
    }

    /// This instance's opaque state, serialized by the library's own `cscript_state_write` into
    /// exactly `cscript_state_size` bytes — the save half of the checkpoint state contract.
    /// Empty for a state the library reports as zero-sized (a `NULL` state, typically).
    pub fn state_bytes(&self) -> Result<Vec<u8>, CScriptError> {
        let io = self
            .library
            .state_io
            .ok_or_else(|| CScriptError::StateContractNotExported {
                path: self.library.path.clone(),
            })?;
        // SAFETY: `self.state` came from this same library's own `cscript_start`/`cscript_clone`/
        // `cscript_state_read`; `size` is documented as read-only on it.
        let _call = InFlight::enter(&self.label, "cscript_state_size");
        let len = unsafe { (io.size)(self.state) };
        let mut bytes = vec![0_u8; len];
        if len > 0 {
            // SAFETY: `bytes` is exactly the `len` bytes the contract promises `write` room
            // for, valid for the duration of the call.
            unsafe { (io.write)(self.state, bytes.as_mut_ptr()) };
        }
        Ok(bytes)
    }

    /// Replaces this instance's state with one rebuilt by the library's own `cscript_state_read`
    /// from `bytes` (as produced by [`Self::state_bytes`], possibly in another process) — the
    /// load half of the checkpoint state contract. The previous state is released through
    /// `cscript_free` if the library exported it, exactly as on drop.
    pub fn restore_state(&mut self, bytes: &[u8]) -> Result<(), CScriptError> {
        let io = self
            .library
            .state_io
            .ok_or_else(|| CScriptError::StateContractNotExported {
                path: self.library.path.clone(),
            })?;
        // SAFETY: `bytes` is a valid slice for the duration of the call; the callee is
        // documented to return a fresh, independently owned state (or NULL for none).
        let _call = InFlight::enter(&self.label, "cscript_state_read");
        let new_state = unsafe { (io.read)(bytes.as_ptr(), bytes.len()) };
        if let Some(free) = self.library.free {
            if !self.state.is_null() {
                // SAFETY: the old `state` was returned by this same library and is released
                // exactly once, here, before the pointer is overwritten below.
                unsafe { free(self.state) };
            }
        }
        self.state = new_state;
        Ok(())
    }
}

impl Clone for CScriptInstance {
    /// # Panics
    /// If this instance's library didn't export `cscript_clone`. See the module doc comment,
    /// "Adaptive step-size control and instance cloning" — callers that need to handle this
    /// without panicking should check [`CScriptInstance::supports_clone`] first, or use
    /// [`CScriptInstance::try_clone`] directly.
    fn clone(&self) -> Self {
        self.try_clone().unwrap_or_else(|| {
            panic!(
                "cannot clone a CScriptInstance whose library does not export cscript_clone \
                 (required for general-simulator's adaptive step-size control); either export \
                 cscript_clone from this library or run with a fixed --dt"
            )
        })
    }
}

impl Drop for CScriptInstance {
    fn drop(&mut self) {
        if let Some(free) = self.library.free {
            if !self.state.is_null() {
                // SAFETY: `state` was returned by this same library's own `cscript_start`, and
                // this is the only place it is ever freed.
                let _call = InFlight::enter(&self.label, "cscript_free");
                unsafe { free(self.state) };
            }
        }
    }
}

/// Caches loaded libraries by path, so several block instances naming the same `lib=` file
/// share one `dlopen`'d image while each still gets its own [`CScriptInstance`] (own state
/// pointer) — see the module doc comment, "Multi-instance state."
/// The ABI version of the table handed to a block. See `include/gsim_cscript.h`.
const HOST_ABI: c_uint = 1;

/// The table of host functions a block may call. Mirrors `gsim_cscript_host` exactly.
#[repr(C)]
struct HostTable {
    abi: c_uint,
    ctx: *mut c_void,
    /// Reserved (#65's second half). Null today, and the header's `gsim_event` checks for it.
    event: Option<extern "C" fn(*mut c_void, c_int, *const c_char, *const c_char)>,
    watch: Option<extern "C" fn(*mut c_void, *const c_char, f64)>,
}

/// One thing a block reported, as it crossed the boundary (#65).
///
/// Severity is the block's; the **action** is not. A block that said "stop the run" would be
/// deciding policy for a deck it cannot see, and the same library is used by different decks —
/// so this carries what was observed and the deck decides what to do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockReport {
    /// `GSIM_INFO`, `GSIM_WARNING` or `GSIM_ERROR` as the block passed it. Mapped by the
    /// caller, which owns the vocabulary its log is written in.
    pub severity: i32,
    /// What the block called this observation. Becomes a rule name in the log.
    pub name: String,
    pub message: String,
}

/// Where a block's published values land until the engine takes them.
///
/// Owned by the registry and never moved, so the pointer handed to C stays valid for the whole
/// run — a pointer into a Rust stack frame would be a lifetime to re-argue at every call site.
#[derive(Debug, Default)]
pub struct WatchSink {
    published: std::cell::RefCell<Vec<(String, f64)>>,
    reported: std::cell::RefCell<Vec<BlockReport>>,
}

impl WatchSink {
    fn push(&self, name: String, value: f64) {
        self.published.borrow_mut().push((name, value));
    }

    fn report(&self, report: BlockReport) {
        self.reported.borrow_mut().push(report);
    }

    /// Take everything reported since the last drain — see [`Self::drain`] for why the host
    /// holds these rather than the block.
    pub fn drain_reports(&self) -> Vec<BlockReport> {
        std::mem::take(&mut *self.reported.borrow_mut())
    }

    /// Take everything published since the last drain.
    ///
    /// The engine drains **after each block call** and keeps the values only for a step it
    /// accepts. An adaptive step that is rejected re-runs the block graph at a smaller `dt`, so
    /// a block's `output` is genuinely called for steps that are thrown away — and the block
    /// cannot know which it was. The host can, which is why the host owns this and not a buffer
    /// the block fills.
    pub fn drain(&self) -> Vec<(String, f64)> {
        std::mem::take(&mut *self.published.borrow_mut())
    }
}

/// What `watch` does: copy the name out of C's memory and record it.
///
/// `name` is borrowed for the duration of the call, so it is copied here and never held. A name
/// that is not UTF-8 is dropped rather than guessed at: the engine's signal names are strings,
/// and a lossy conversion would publish a value under a name nobody wrote.
extern "C" fn watch_trampoline(ctx: *mut c_void, name: *const c_char, value: f64) {
    if ctx.is_null() || name.is_null() {
        return;
    }
    // SAFETY: `ctx` is the pointer this crate handed to `cscript_set_host`, which points at a
    // `WatchSink` the registry owns for the whole run. The call is synchronous, from inside a
    // call this crate made, on the same thread.
    let sink = unsafe { &*(ctx as *const WatchSink) };
    // SAFETY: the block passes a NUL-terminated string it owns for the duration of the call,
    // which is the contract the header states.
    let text = unsafe { std::ffi::CStr::from_ptr(name) };
    if let Ok(name) = text.to_str() {
        if !name.is_empty() && value.is_finite() {
            sink.push(name.to_string(), value);
        }
    }
}

/// What `event` does: copy both strings out of C's memory and record them.
///
/// Same contract as [`watch_trampoline`]: the strings are borrowed for the call and copied
/// here. A message that is not UTF-8 is replaced rather than dropped — unlike a watched value,
/// a report with a mangled message is still a report that something happened, and losing it
/// entirely would hide the event to protect its text.
extern "C" fn event_trampoline(
    ctx: *mut c_void,
    severity: c_int,
    name: *const c_char,
    message: *const c_char,
) {
    if ctx.is_null() || name.is_null() {
        return;
    }
    // SAFETY: as `watch_trampoline` — `ctx` is the registry-owned sink this crate handed over,
    // and the call is synchronous from inside a call this crate made.
    let sink = unsafe { &*(ctx as *const WatchSink) };
    let text = |pointer: *const c_char| -> Option<String> {
        if pointer.is_null() {
            return None;
        }
        // SAFETY: the header specifies a NUL-terminated string owned for the call's duration.
        Some(
            unsafe { std::ffi::CStr::from_ptr(pointer) }
                .to_string_lossy()
                .into_owned(),
        )
    };
    let Some(name) = text(name).filter(|n| !n.is_empty()) else {
        return;
    };
    sink.report(BlockReport {
        severity,
        name,
        message: text(message).unwrap_or_default(),
    });
}

#[derive(Default)]
pub struct CScriptRegistry {
    libraries: BTreeMap<PathBuf, Arc<CScriptLibrary>>,
    /// Boxed so its address is stable: C holds this pointer for the whole run.
    sink: Box<WatchSink>,
}

impl CScriptLibrary {
    /// What this library can be shown to be — see [`LibraryProvenance`].
    pub fn provenance(&self) -> &LibraryProvenance {
        &self.provenance
    }
}

impl CScriptRegistry {
    /// Everything this run's blocks have reported since the last call (#65).
    ///
    /// Drained by the engine after each block call, like [`Self::drain_watches`], and for the
    /// same reason: a rejected adaptive step re-runs the block graph, so a report has to be
    /// held until the step it belongs to is accepted.
    pub fn drain_reports(&self) -> Vec<BlockReport> {
        self.sink.drain_reports()
    }

    /// Everything this run's blocks have published since the last call (#65).
    ///
    /// Drained by the engine after each block call, and kept only for a step it accepts: see
    /// [`WatchSink::drain`].
    pub fn drain_watches(&self) -> Vec<(String, f64)> {
        self.sink.drain()
    }

    /// Every library this registry has loaded, in path order (#139).
    ///
    /// The engine reports what it loaded; it does not judge whether the netlist and the
    /// artifact agree, which it cannot do without knowing the netlist's own parameters. What
    /// this makes possible is that a mismatch is **visible** — to a human reading the log, to
    /// an analysis script reading the events file, and to a front end that did not perform the
    /// check itself. The thing that made this failure dangerous was that it left no trace.
    pub fn loaded(&self) -> Vec<&LibraryProvenance> {
        self.libraries
            .values()
            .map(|lib| lib.provenance())
            .collect()
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Loads `path` if not already cached (resolving every optional symbol this crate knows
    /// about, regardless of which contract the caller ultimately needs — see
    /// [`CScriptLibrary::load`]'s own doc comment), returning the cached/loaded `Arc`.
    fn load_cached(&mut self, path: &Path) -> Result<Arc<CScriptLibrary>, CScriptError> {
        if let Some(library) = self.libraries.get(path) {
            Ok(library.clone())
        } else {
            let library = Arc::new(CScriptLibrary::load(path)?);
            // Once per library, before any instance exists, which is what the header promises.
            // A library that does not export it is unaffected and simply cannot report.
            if let Some(set_host) = library.set_host {
                let table = HostTable {
                    abi: HOST_ABI,
                    ctx: &*self.sink as *const WatchSink as *mut c_void,
                    event: Some(event_trampoline),
                    watch: Some(watch_trampoline),
                };
                // SAFETY: the table is borrowed for this call only -- the header specifies that
                // a block **copies** it rather than keeping the pointer, which is what makes a
                // stack local correct here. What must outlive the call is the `WatchSink` that
                // `ctx` points at, and the registry owns that for the whole run. A block is
                // told to ignore a table whose `abi` it does not know.
                unsafe { set_host(&table as *const HostTable) };
            }
            self.libraries.insert(path.to_path_buf(), library.clone());
            Ok(library)
        }
    }

    /// Loads `path` if not already cached, then creates and returns a fresh instance from it
    /// (its own `cscript_start()` call, its own state) using the **plain** contract: requires
    /// `cscript_output` (via [`CScriptInstance::call`]), for a block with `xc_count == 0`.
    pub fn instantiate(&mut self, path: &Path) -> Result<CScriptInstance, CScriptError> {
        let library = self.load_cached(path)?;
        if library.output.is_none() {
            return Err(CScriptError::MissingSymbol {
                path: path.to_path_buf(),
                symbol: "cscript_output",
                // In the block author's terms (#274): which functions this block's `xc_count`
                // asks for. The two contracts are `instantiate` and `instantiate_xc` here.
                message: "the block's `xc_count` is 0, so the library must export \
                          `cscript_output`; with `xc_count` above 0 it must export \
                          `cscript_derivative` and `cscript_output_xc` instead"
                    .to_string(),
            });
        }
        Ok(CScriptInstance::new(library))
    }

    /// Loads `path` if not already cached, then creates and returns a fresh instance from it
    /// using the **continuous-state (`xc`)** contract: requires `cscript_derivative` and
    /// `cscript_output_xc` (via [`CScriptInstance::rk4_step_xc`]/[`CScriptInstance::call_xc`]),
    /// for a block with `xc_count > 0`. See the module doc comment, "The optional
    /// continuous-state (`xc`) contract."
    pub fn instantiate_xc(&mut self, path: &Path) -> Result<CScriptInstance, CScriptError> {
        let library = self.load_cached(path)?;
        if library.derivative.is_none() {
            return Err(CScriptError::MissingSymbol {
                path: path.to_path_buf(),
                symbol: "cscript_derivative",
                message: XC_CONTRACT.to_string(),
            });
        }
        if library.output_xc.is_none() {
            return Err(CScriptError::MissingSymbol {
                path: path.to_path_buf(),
                symbol: "cscript_output_xc",
                message: XC_CONTRACT.to_string(),
            });
        }
        Ok(CScriptInstance::new(library))
    }
}
