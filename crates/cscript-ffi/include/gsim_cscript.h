/* gsim_cscript.h -- the ABI a `kind=cscript` block implements.
 *
 * Include this instead of retyping the prototypes. Every block in every project this header
 * was written for had retyped them by hand, because there was no header to include, and a
 * hand-typed prototype is one of the few mistakes in this contract that a compiler cannot
 * catch and a Linux test run cannot see:
 *
 *   On x86-64 System V, integer/pointer arguments and floating-point arguments are assigned
 *   from *separate* register files. A `cscript_output` declared as
 *   `(state, t, dt, in, in_len, out, out_len)` -- a plausible, wrong guess -- therefore puts
 *   `state`, `in`, `in_len` and `out` in the same registers as the real
 *   `(state, in, in_len, dt, out, out_len)`, and `dt` in the same float register. It produces
 *   numbers correct to the last digit, with no diagnostic from `-Wall -Wextra`.
 *
 *   Windows x64 assigns the first four arguments to RCX, RDX, R8, R9 *positionally regardless
 *   of class*. The same declaration there reads the caller's `in` pointer as `dt` and builds
 *   its own `in` pointer out of the integer `in_len`, then dereferences it in a loop. A crash,
 *   or garbage.
 *
 * So the prototypes have to be right, and the only way to be sure of that is to take them from
 * the engine rather than from memory. This header is that copy, and
 * `crates/cscript-ffi/tests/published_header.rs` compiles a block against it and loads it
 * through the real loader, so a drift between the two is a failing test rather than a wrong
 * waveform.
 *
 * Usage:
 *
 *     #include "gsim_cscript.h"
 *
 *     int cscript_arity(int *in_len, int *out_len) { *in_len = 1; *out_len = 1; return 0; }
 *     void *cscript_start(void) { return NULL; }
 *     void cscript_output(void *state, const double *in, int in_len, double dt,
 *                         double *out, int out_len) {
 *         (void)state; (void)in_len; (void)dt; (void)out_len;
 *         out[0] = 2.0 * in[0];
 *     }
 *
 *     cc -shared -fPIC -O2 -I <this directory> -o libctrl.so ctrl.c shared/law.c -lm
 *
 * Declaring a function here and not defining it is fine: every symbol below except
 * `cscript_start` is optional, and what each one's absence means is in `cscript-ffi`'s own
 * module documentation. The header declares the whole contract so that whichever subset a
 * block implements, it implements with the right signature.
 *
 * There is no `t` anywhere in this ABI. A `cscript` block never receives absolute time; a
 * block that needs it takes it as an input signal.
 *
 * In C++ this header's declarations are already wrapped in `extern "C"`, which is what keeps
 * the exported names unmangled. Nothing else is needed.
 *
 * SPDX-License-Identifier: the license of the general-simulator repository (see its LICENSE).
 */

#ifndef GSIM_CSCRIPT_H
#define GSIM_CSCRIPT_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

/* ---------------------------------------------------------------------------------------------
 * Required.
 * ------------------------------------------------------------------------------------------ */

/* Called once per block instance, when the instance is created. Return an opaque pointer to
 * this instance's own state (typically malloc'd), or NULL if the block carries no state.
 *
 * Two instances naming the same library share one loaded image but each get their own call to
 * this and their own returned pointer, so per-instance state is never accidentally shared. */
void *cscript_start(void);

/* ---------------------------------------------------------------------------------------------
 * One of these two contracts, depending on whether the block owns continuous state.
 * ------------------------------------------------------------------------------------------ */

/* The plain contract: called once per resolved transient step.
 *
 * `state` is whatever this instance's `cscript_start` returned. `in`/`in_len` is this step's
 * input vector, in the order the netlist wires it. `dt` is the step just taken. Write exactly
 * `out_len` values into `out`.
 *
 * Read-only in spirit when `cscript_update` is also exported: see that function. */
void cscript_output(void *state, const double *in, int in_len, double dt, double *out,
                    int out_len);

/* The `xc` contract, for a block declaring `xc_count > 0`: the engine owns and integrates the
 * continuous state and this block says only what its derivative is.
 *
 * Write exactly `xc_dot_len` values into `xc_dot`. Never mutate `xc`. */
void cscript_derivative(void *state, const double *in, int in_len, const double *xc, int xc_len,
                        double *xc_dot, int xc_dot_len);

/* The `xc` contract's output function, which additionally sees the engine-owned continuous
 * state. Write exactly `out_len` values into `out`. */
void cscript_output_xc(void *state, const double *in, int in_len, double dt, const double *xc,
                       int xc_len, double *out, int out_len);

/* ---------------------------------------------------------------------------------------------
 * Optional.
 * ------------------------------------------------------------------------------------------ */

/* Declare how many inputs and outputs this block was built for, and return 0; return non-zero
 * to decline (which is treated exactly as if the symbol were absent). Write a negative value
 * for a side this block is genuinely variadic on.
 *
 * Worth exporting from every block. It is the one thing the engine checks against the netlist
 * before the first step, and without it a disagreement is an out-of-bounds C array access --
 * a silent wrong answer rather than an error. */
int cscript_arity(int *in_len, int *out_len);

/* Advance this block's own discrete state, once per step, after `cscript_output`/
 * `cscript_output_xc` has been called. Exporting this is what lets the output function be a
 * pure read of the state: a solver may call the output function more than once per step. */
void cscript_update(void *state, const double *in, int in_len, double dt, const double *xc,
                    int xc_len);

/* When this block next wants to be sampled, in seconds from now. Required when the block's
 * netlist line declares `ts=variable`, and never called otherwise. Must return > 0. */
double cscript_next_sample_hit(void *state, const double *in, int in_len, const double *xc,
                               int xc_len);

/* Release whatever `cscript_start` returned. Omit it for a block whose state is NULL or
 * otherwise needs no freeing. */
void cscript_free(void *state);

/* Return an independent copy of `state`. Required only for an adaptive-step run, which has to
 * clone every block's state before each trial step; a fixed-step run never calls it. */
void *cscript_clone(void *state);

/* ---------------------------------------------------------------------------------------------
 * The checkpoint state contract: all three, or none. Exporting one or two is refused at load.
 * ------------------------------------------------------------------------------------------ */

/* How many bytes `cscript_state_write` will write for this state. */
size_t cscript_state_size(const void *state);

/* Serialize `state` into `out`, which the caller has sized with `cscript_state_size`. */
void cscript_state_write(const void *state, unsigned char *out);

/* Rebuild a state from `len` bytes written by `cscript_state_write`, returning it exactly as
 * `cscript_start` would. */
void *cscript_state_read(const unsigned char *in, size_t len);

/* ---------------------------------------------------------------------------------------------
 * Reporting: a block can publish a value the circuit does not carry (#65).
 *
 * A block that computes something can also notice something, and until now it could only fold
 * that into an output signal and hope a rule was written against the number. An estimated flux,
 * a computed temperature, a state machine's state: all of them had to become circuit-facing
 * outputs, or be invisible.
 *
 * The host hands the block a small table of function pointers once, after the library is loaded
 * and before `cscript_start`. A library that does not export `cscript_set_host` is unaffected
 * and loads exactly as before -- this is an optional symbol like every other one above.
 *
 * ## Why the host owns the call, and not a buffer the block fills
 *
 * An adaptive step that is **rejected** re-runs the whole block graph at a smaller `dt`, so
 * this function is genuinely called for steps that are then thrown away -- and the block has no
 * way to know which it was. The host does, so the host buffers and keeps only what an accepted
 * step produced. A block writing into a buffer the host polls would report things that never
 * happened.
 *
 * ## What is delivered today
 *
 * `watch` is. `event` is reserved and this engine passes a null pointer for it; `gsim_event`
 * below checks and does nothing, so a source using it builds and runs either way. Ask the
 * binary rather than guessing: `general-simulator --capabilities` prints `cscript_report=watch`
 * when watching is delivered, and will name more as more is.
 * ------------------------------------------------------------------------------------------ */

/* Bumped when the layout below changes. The host refuses a table whose `abi` it does not know,
 * rather than reading a field that has moved. */
#define GSIM_CSCRIPT_HOST_ABI 1u

/* Severity levels, matching the engine's own rule severities -- a block's report is not a new
 * kind of thing, and goes through the same log with the same levels. */
#define GSIM_INFO 0
#define GSIM_WARNING 1
#define GSIM_ERROR 2

typedef struct {
  unsigned int abi; /* GSIM_CSCRIPT_HOST_ABI */
  void *ctx;        /* Opaque to the block. Hand it back unchanged. */
  /* Reserved; null in this engine. See "What is delivered today" above. */
  void (*event)(void *ctx, int severity, const char *name, const char *message);
  /* Publish `value` under `name` for the step now being computed. `name` is borrowed for the
   * duration of the call and copied by the host, so a string literal or a stack buffer is
   * fine. */
  void (*watch)(void *ctx, const char *name, double value);
} gsim_cscript_host;

/* Optional. Called once per library, after load and before `cscript_start`.
 *
 * The table is **borrowed for the duration of this call** -- copy it, do not keep the pointer.
 * What outlives the call is `ctx`, which the host owns for the whole run. (The boilerplate
 * below copies it for you; this matters only if you write `cscript_set_host` yourself.) */
void cscript_set_host(const gsim_cscript_host *host);

/* ---------------------------------------------------------------------------------------------
 * The boilerplate, so a block writes one line.
 *
 * Define GSIM_CSCRIPT_IMPLEMENT_HOST in exactly one translation unit before including this
 * header. It defines `cscript_set_host` and the two helpers below. Without it the helpers are
 * still declared, so a multi-file block can call them from any file and link once.
 *
 * Both helpers are safe when no host was ever set -- an older engine, a test harness, a
 * standalone build -- in which case they do nothing. A facility that crashed instead would make
 * a source untestable outside the engine it reports to.
 * ------------------------------------------------------------------------------------------ */

#ifdef GSIM_CSCRIPT_IMPLEMENT_HOST

/* A copy, not a pointer: the table the host passes is borrowed for that call only, and keeping
 * the pointer would leave this block reading whatever later occupied that memory. `ctx` is the
 * one thing inside it that the host keeps alive. */
static gsim_cscript_host gsim__host;
static int gsim__have_host = 0;

void cscript_set_host(const gsim_cscript_host *host) {
  /* An unknown ABI is ignored rather than trusted: the fields this block was compiled against
   * may not be where the host put them. */
  if (host && host->abi == GSIM_CSCRIPT_HOST_ABI) {
    gsim__host = *host;
    gsim__have_host = 1;
  }
}

void gsim_watch(const char *name, double value) {
  if (gsim__have_host && gsim__host.watch) {
    gsim__host.watch(gsim__host.ctx, name, value);
  }
}

void gsim_event(int severity, const char *name, const char *message) {
  if (gsim__have_host && gsim__host.event) {
    gsim__host.event(gsim__host.ctx, severity, name, message);
  }
}

#else

void gsim_watch(const char *name, double value);
void gsim_event(int severity, const char *name, const char *message);

#endif /* GSIM_CSCRIPT_IMPLEMENT_HOST */

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* GSIM_CSCRIPT_H */
