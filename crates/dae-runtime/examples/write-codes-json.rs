//! Regenerates `docs/contract/solve-codes.json` from `dae_runtime::diagnostic::REGISTRY` (#195).
//!
//! `cargo run -p dae-runtime --example write-codes-json`. The file is generated, never edited
//! by hand: a test in `diagnostic.rs` fails when the committed copy differs from the registry.

use std::path::Path;

fn main() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/contract/solve-codes.json");
    std::fs::write(&path, dae_runtime::diagnostic::contract_json())
        .unwrap_or_else(|e| panic!("writing {}: {e}", path.display()));
    println!("wrote {}", path.display());
}
