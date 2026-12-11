# Summary

[Introduction](introduction.md)

# Getting started

- [Installing and building](getting-started.md)
- [Your first netlist](first-netlist.md)
- [Reading the output](reading-output.md)
- [What a signal is, beside its name](signal-metadata.md)
- [Runs too large to open](large-runs.md)

# The netlist and device-file grammar

- [Grammar overview](netlist-grammar.md)
- [PWL devices: diodes and ideal switches](pwl-devices.md)
- [Gate bindings (fixed, PWM, block-driven)](gate-bindings.md)
- [Signals: `meas:`, `prev:`, and same-step references](signals.md)

# The continuous-block library

- [Block library overview](block-library.md)
- [Component Reference](component-reference.md)
- [Sources and math operations](sources-and-math.md)
- [Dynamic blocks (PID, state-space, transfer function)](dynamic-blocks.md)
- [Coordinate transforms (Clarke/Park) and PLL](coordinate-transforms.md)
- [The PMSM block](pmsm.md)
- [The CScript escape hatch](cscript.md)
- [The Python escape hatch](python-blocks.md)
- [The Octave escape hatch](octave-blocks.md)

# CLI reference

- [Command-line flags](cli-reference.md)
- [Fixed vs. adaptive time stepping](time-stepping.md)
- [Checkpoint and resume](checkpoint-resume.md)

# Rules and diagnostics

- [Rules and ratings: making a wrong run say so](rules-and-ratings.md)
- [Ports and efficiency: is this a converter at all?](ports-and-efficiency.md)
- [Losses: what a converter is really limited by](losses.md)
- [Messages and diagnostic codes](messages.md)

# Post-processing measurements

- [`kind=measure`: ngspice/Xyce-style .measure statements](measurements.md)
- [Measured waveforms: a capture as a source, and as a reference](measured-waveforms.md)

# Worked examples

- [Buck converter (open-loop and PID)](examples/buck.md)
- [Boost and LLC: when duty is the wrong control variable](examples/boost-llc.md)
- [Three-phase PFC active front end](examples/pfc.md)
- [PMSM field-oriented-control drive](examples/pmsm-drive.md)

# Reference

- [Validation against ngspice and Xyce](validation.md)
- [Troubleshooting and gotchas](gotchas.md)
- [FAQ](faq.md)
