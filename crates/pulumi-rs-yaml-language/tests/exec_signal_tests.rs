// Author: spicyzhug@gmail.com
// Copyright: lituus-io, all rights reserved

//! `exec` writes the stripped project over the author's files while its
//! command runs and puts the originals back afterwards. A signal must not
//! come between the two: the handler restored on SIGINT only, so a SIGTERM
//! (what a CI runner, a container stop or a plain `kill` sends) ended the
//! wrapper with the author's `{% %}` lines gone from their own files.

#![cfg(unix)]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const HOST: &str = env!("CARGO_BIN_EXE_pulumi-language-yaml");

const PROJECT: &str = "name: signalled\nruntime: yaml\n{% set region = 'us' %}\nvariables:\n  where: \"{{ region }}\"\n";

/// Runs `exec -- sleep`, waits for the project file to be stripped, sends
/// `signal`, and returns the wrapper's exit code and the file as it is left.
fn interrupted_by(signal: &str) -> (Option<i32>, String) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("Pulumi.yaml");
    std::fs::write(&file, PROJECT).unwrap();

    let mut child = Command::new(HOST)
        .args(["exec", "--", "sleep", "20"])
        .current_dir(dir.path())
        .env_remove("PULUMI_YAML_JINJA")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    while std::fs::read_to_string(&file).unwrap() == PROJECT {
        assert!(
            child.try_wait().unwrap().is_none(),
            "exec ended before stripping the project"
        );
        assert!(Instant::now() < deadline, "the project was never stripped");
        std::thread::sleep(Duration::from_millis(10));
    }
    // The handler is installed after the files are written; give it the
    // moment it needs, as a real signal would arrive later still.
    std::thread::sleep(Duration::from_millis(300));

    let sent = Command::new("kill")
        .args([signal, &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success(), "kill {signal}");

    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("exec did not end on {signal}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    (status.code(), std::fs::read_to_string(&file).unwrap())
}

#[test]
fn a_terminated_exec_puts_the_authors_files_back() {
    let (code, left) = interrupted_by("-TERM");
    assert_eq!(left, PROJECT);
    assert_eq!(code, Some(130));
}

#[test]
fn a_hung_up_exec_puts_the_authors_files_back() {
    let (code, left) = interrupted_by("-HUP");
    assert_eq!(left, PROJECT);
    assert_eq!(code, Some(130));
}

#[test]
fn an_interrupted_exec_puts_the_authors_files_back() {
    let (code, left) = interrupted_by("-INT");
    assert_eq!(left, PROJECT);
    assert_eq!(code, Some(130));
}
