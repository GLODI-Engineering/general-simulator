//! `which` tells the truth about which file a name will run (#123).
//!
//! `octave-ffi` turns an `octfunc` block's `path=` into an `addpath` of the file's parent and
//! then calls the function **by name**. Octave resolves a name against its whole search path
//! and the current working directory comes first, so `path=` never selected the file that runs.
//!
//! The fix depends entirely on one property: that `which` in a *persistent* session reports the
//! same resolution the call itself uses, including when two directories define the same name.
//! These tests are that property, pinned.

use std::io::Write;

use octave_ffi::OctaveSession;

/// Two directories, each defining `dbl2`, with different answers. Returns their paths.
fn two_definitions(root: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let here = root.join("here");
    let other = root.join("other");
    std::fs::create_dir_all(&here).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let write = |dir: &std::path::Path, body: &str| {
        let mut file = std::fs::File::create(dir.join("dbl2.m")).unwrap();
        file.write_all(format!("function y = dbl2(u)\n  {body}\nend\n").as_bytes())
            .unwrap();
    };
    write(&here, "y = 999;");
    write(&other, "y = 2*u;");
    (here, other)
}

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("gsim-which-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

/// The defect itself, reproduced: the **working directory** outranks the directory the netlist
/// named, and `which` says so.
///
/// This is the case #123 measured, and it is the one that cannot be argued away. `addpath`
/// *prepends*, so a later `addpath` does outrank an earlier one -- an assumption this test made
/// at first and Octave corrected. The working directory is different: it is searched before the
/// path entirely, so no `addpath` the runtime performs can take precedence over it.
///
/// Asserting the wrong answer deliberately. The fix is not to make `addpath` win; it is to
/// notice and refuse.
#[test]
fn the_working_directory_outranks_the_directory_the_netlist_names() {
    let root = temp_root("precedence");
    let (here, other) = two_definitions(&root);

    // Octave's working directory is `here`, which is how a solver launched from a scratch
    // directory ends up resolving against a directory the user never chose.
    //
    // Given to the child rather than set on this process. `std::env::set_current_dir` would
    // change it for the whole process, and cargo runs this file's four tests as threads of one
    // process -- which is exactly what made this suite fail about half the time (#162), once
    // with an assertion naming another test's temporary directory.
    let mut session =
        OctaveSession::spawn_in(&here).expect("octave-cli must be on PATH for this test");
    session.add_path(&other).unwrap();

    let resolved = session.which("dbl2").unwrap();
    let call = session.call("dbl2", &[3.0], 1).unwrap();

    assert_eq!(
        std::path::Path::new(&resolved).canonicalize().unwrap(),
        here.join("dbl2.m").canonicalize().unwrap(),
        "the working directory should win over an addpath; `which` said {resolved}"
    );
    // And the call agrees with `which`, which is the whole point: it is the same resolution,
    // so comparing `which`'s answer with `path=` is comparing the thing that will actually run.
    assert_eq!(
        call,
        vec![999.0],
        "the call ran a different file from the one `which` named"
    );

    // Dropped before the directory it is sitting in goes away: Octave answers
    // "unable to find current directory" once its cwd has been removed underneath it.
    drop(session);
    let _ = std::fs::remove_dir_all(&root);
}

/// With only the named directory on the path, `which` names that file — so the comparison the
/// runtime makes passes for a netlist that is telling the truth.
#[test]
fn which_names_the_file_when_there_is_no_competition() {
    let root = temp_root("single");
    let (_here, other) = two_definitions(&root);

    let mut session = OctaveSession::spawn().expect("octave-cli must be on PATH for this test");
    session.add_path(&other).unwrap();

    let resolved = session.which("dbl2").unwrap();
    assert_eq!(
        std::path::Path::new(&resolved).canonicalize().unwrap(),
        other.join("dbl2.m").canonicalize().unwrap()
    );
    assert_eq!(session.call("dbl2", &[3.0], 1).unwrap(), vec![6.0]);

    let _ = std::fs::remove_dir_all(&root);
}

/// A name that resolves to nothing comes back empty rather than as an error, so the caller can
/// tell "resolves elsewhere" from "does not resolve at all" — they want different messages.
#[test]
fn an_unknown_name_resolves_to_nothing() {
    let mut session = OctaveSession::spawn().expect("octave-cli must be on PATH for this test");
    let resolved = session
        .which("gsim_no_such_function_anywhere_123")
        .expect("asking about an unknown name is not an error");
    assert!(
        resolved.is_empty(),
        "an unknown name should resolve to nothing, got {resolved:?}"
    );
}

/// The session stays usable afterwards — `which` is an ordinary call on a long-lived session,
/// and a block asks it at construction, before any step has run.
#[test]
fn the_session_still_works_after_asking() {
    let root = temp_root("usable");
    let (_here, other) = two_definitions(&root);
    let mut session = OctaveSession::spawn().expect("octave-cli must be on PATH for this test");
    session.add_path(&other).unwrap();
    let _ = session.which("dbl2").unwrap();
    let _ = session.which("gsim_no_such_function_anywhere_123").unwrap();
    assert_eq!(session.call("dbl2", &[4.0], 1).unwrap(), vec![8.0]);
    let _ = std::fs::remove_dir_all(&root);
}
