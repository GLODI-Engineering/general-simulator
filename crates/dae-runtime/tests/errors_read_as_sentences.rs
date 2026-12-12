//! Every `DaeError` a user can reach reads as a sentence, not as a Rust `Debug` dump.
//!
//! The defect this guards against is the one a reader cannot work around: a `Debug` derive
//! reaching stderr shows a struct literal (`CScript(Load { path: "./gain.so", message:
//! "dlopen failed" })`) where a sentence was written and never used. The check is crude on
//! purpose -- a rendered error containing `{`, `}` or ` { ` is a `Debug` derive leaking, and no
//! sentence this crate writes needs a brace.
//!
//! Exhaustiveness is enforced by the compiler, not by this file: `Display for DaeError` matches
//! every variant by name with no wildcard arm, so a new variant cannot be added without
//! writing its sentence. This file checks that the sentences are *sentences*, and pins the two
//! the code-block path depends on most.

use std::collections::BTreeMap;
use std::path::PathBuf;

use dae_runtime::{
    simulate_transient_gated, DaeError, GateState, SolveLocation, SwitchConfiguration, TimeStep,
    TransientRun,
};
use pwl_devices::{IdealDiode, IdealSwitch};

/// One instance of every variant that does not need a foreign error value to construct, plus
/// the three FFI-wrapping ones, which are the whole reason this issue exists.
fn representative_errors() -> Vec<DaeError> {
    vec![
        DaeError::Parse("unterminated .subckt".to_string().into()),
        DaeError::Io("broken pipe".to_string()),
        DaeError::StopRequested,
        DaeError::UnknownDiodeInput {
            name: "D1".to_string(),
            line: None,
        },
        DaeError::DiodeWithoutParameters {
            element: "D1".to_string(),
            line: Some(3),
        },
        DaeError::UnknownBlockInput("CTRL".to_string()),
        DaeError::AlgebraicLoop {
            cycle: vec!["A".to_string(), "B".to_string(), "A".to_string()],
        },
        DaeError::CScript(cscript_ffi::CScriptError::Load {
            path: PathBuf::from("./gain.so"),
            message: "dlopen failed".to_string(),
        }),
        DaeError::CScript(cscript_ffi::CScriptError::MissingSymbol {
            path: PathBuf::from("./gain.so"),
            symbol: "cscript_output",
            message: "not found".to_string(),
        }),
        DaeError::CScriptRequiresCloneForAdaptiveStep {
            block_name: "G1".to_string(),
        },
        DaeError::CScriptRequiresNextSampleHitForVariableSampleTime {
            block_name: "G1".to_string(),
        },
        DaeError::CScriptArityMismatch {
            block_name: "G1".to_string(),
            declared_inputs: Some(1),
            declared_outputs: Some(1),
            netlist_inputs: 1,
            netlist_outputs: 2,
        },
        DaeError::PythonSupportNotCompiledIn {
            block_name: "G1".to_string(),
        },
        DaeError::Octave(octave_ffi::OctaveError::NotFound {
            message: "No such file or directory (os error 2)".to_string(),
        }),
        DaeError::Octave(octave_ffi::OctaveError::Runtime {
            message: "'nosuchvariable' undefined near line 3, column 13".to_string(),
            location: Some(octave_ffi::OctaveLocation {
                file: Some("/project/ctrl.m".to_string()),
                line: Some(3),
                column: Some(13),
            }),
        }),
        DaeError::OctBlockMissingRequiredFile {
            block_name: "G1".to_string(),
            expected_path: PathBuf::from("./ctl/ctl_output.m"),
        },
        DaeError::OctBlockRequiresNextSampleHitForVariableSampleTime {
            block_name: "G1".to_string(),
        },
        DaeError::OctBlockDoesNotSupportAdaptiveStep {
            block_name: "G1".to_string(),
        },
        DaeError::AdaptiveStepStalled {
            steps_taken: 100,
            t_reached: 1e-6,
            t_final: 1e-3,
        },
        DaeError::GateTargetNotSig2Voltage {
            gate: "GD".to_string(),
            block: "PWM".to_string(),
            found_kind: "pid",
        },
        DaeError::SourceNotSig2PhysicalConverter {
            source: "V1".to_string(),
            block: "CTRL".to_string(),
            expected_kind: "sig2phys",
            found_kind: "pid",
        },
        DaeError::Sig2PhysUsedAsCircuitNode {
            block: "VDRV".to_string(),
            element: "R1".to_string(),
            node: "VDRV".to_string(),
        },
        DaeError::DuplicateBlockName("G1".to_string()),
        DaeError::WaveCaptureTooShort {
            block: "SRC".to_string(),
            source: "capture.csv".to_string(),
            covered: 1.999e-3,
            t_final: 3e-3,
        },
        DaeError::CheckpointFormat("unsupported version 9".to_string()),
        DaeError::CheckpointIo {
            path: PathBuf::from("run.ckpt"),
            message: "No such file or directory (os error 2)".to_string(),
        },
        DaeError::CheckpointDeckMismatch {
            unknowns_in_checkpoint: vec!["V(n1)".to_string()],
            unknowns_in_deck: vec!["V(n2)".to_string()],
        },
        DaeError::CheckpointUnsupportedBlock {
            block: "G1".to_string(),
            kind: "octblock",
        },
        DaeError::BlockInitialConditionLength {
            block: "G1".to_string(),
            expected: 2,
            got: 3,
        },
        DaeError::VectorSignalNotSupported {
            block: "G1".to_string(),
        },
        DaeError::VectorSignalSizeMismatch {
            block: "G1".to_string(),
            expected: 3,
            got: 2,
        },
        DaeError::NonFiniteState {
            unknowns: vec!["V(a)".to_string(), "V(m)".to_string()],
        },
        DaeError::NonFiniteMatrix {
            column: 0,
            row: 0,
            unknown: "V(a)".to_string(),
        },
        // The located form, which appends the instant and the switch configuration to the
        // inner failure's own sentence: three more chances for a brace to reach a reader.
        DaeError::Lcp(lcp_solver::LcpError::RayTermination {
            pivots: 7,
            configuration_changed: true,
        })
        .at_step(SolveLocation::in_configuration(
            4999,
            4.9992e-4,
            switch_configuration(),
        )),
        // And the located form whose configuration is not known, which appends the instant
        // alone.
        DaeError::UnknownBlockInput("CTRL".to_string()).at_step(SolveLocation::at(0, 1e-6)),
    ]
}

/// Two switches conducting and one diode blocking, built the only way a caller can build one:
/// out of a run that failed in that configuration.
fn switch_configuration() -> SwitchConfiguration {
    let switch = IdealSwitch::new(0.0, IdealDiode::new(0.0, -1e4, 0.0, 0.7, 1.0));
    let error = simulate_transient_gated(
        TransientRun::new(
            "V1 a 0 5\nR1 a 0 10\nD1 a 0 d\nDSW1 a 0 sw\nDSW2 a 0 sw",
            general_spice_core::Dialect::Ngspice,
            1e-5,
            TimeStep::Fixed(1e-6),
        )
        .with_devices(
            &BTreeMap::from([("D1".to_string(), IdealDiode::new(0.0, -1e4, 0.0, 0.7, 1.0))]),
            &BTreeMap::from([("DSW1".to_string(), switch), ("DSW2".to_string(), switch)]),
        )
        .shared_r_on(0.0),
        |_name, t| {
            if t >= 2.5e-6 {
                GateState::On
            } else {
                GateState::Off
            }
        },
    )
    .expect_err("two ideal switches across an ideal source is a short");
    error
        .location()
        .expect("located at the step the gates closed on")
        .switches
        .clone()
}

#[test]
fn no_error_renders_as_a_debug_dump() {
    for error in representative_errors() {
        let rendered = error.to_string();
        assert!(
            !rendered.contains('{') && !rendered.contains('}'),
            "`{rendered}` reads as a Rust Debug dump, not a sentence (from {error:?})"
        );
        assert!(
            !rendered.is_empty(),
            "a variant rendered as the empty string: {error:?}"
        );
        // A `Debug` derive always leads with the variant's own CamelCase name followed by `(`
        // or ` {`; a sentence does not.
        assert!(
            !rendered.starts_with("CScript(")
                && !rendered.starts_with("Octave(")
                && !rendered.starts_with("PyBlock("),
            "`{rendered}` still leads with a wrapped variant name"
        );
    }
}

#[test]
fn a_python_block_on_a_binary_without_python_is_told_how_to_get_one() {
    let rendered = DaeError::PythonSupportNotCompiledIn {
        block_name: "G1".to_string(),
    }
    .to_string();
    assert!(
        rendered.contains("G1"),
        "the message does not name the block: {rendered}"
    );
    assert!(
        rendered.contains("--features python"),
        "the message does not name the build flag that fixes it: {rendered}"
    );
}

#[test]
fn a_missing_octave_says_to_install_octave() {
    let rendered = DaeError::Octave(octave_ffi::OctaveError::NotFound {
        message: "No such file or directory (os error 2)".to_string(),
    })
    .to_string();
    assert!(
        rendered.contains("octave-cli"),
        "the message does not name the program that is missing: {rendered}"
    );
    assert!(
        rendered.contains("PATH"),
        "the message does not say where it was looked for: {rendered}"
    );
}

#[test]
fn dae_error_is_a_std_error() {
    fn assert_error<E: std::error::Error>(_: &E) {}
    assert_error(&DaeError::StopRequested);
}
