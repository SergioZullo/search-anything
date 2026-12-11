//! Every number option with a value that is not a sane number: a usage error (exit 2), never a panic (101).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

use std::process::Command;

#[test]
fn bad_numbers_are_usage_errors_for_every_number_option() {
    let dir = tempfile::tempdir().unwrap();
    let index = dir.path().join("index");
    let code = dir.path().join("code");
    std::fs::create_dir_all(&code).unwrap();
    let cases: &[(&[&str], &[&str])] = &[
        (
            &["index-service", "--linger"],
            &["inf", "nan", "-1", "1e300", ""],
        ),
        (
            &["index-service", "--wait-with-model"],
            &["inf", "nan", "-1", "1e300", ""],
        ),
        (
            &["index-service", "--new-limit"],
            &["inf", "nan", "-1", "1e300", ""],
        ),
        (
            &["index-service", "--memory-limit"],
            &["inf", "nan", "-1", "1e300", ""],
        ),
        (
            &["index-service", "--threads"],
            &["inf", "nan", "-1", "1e300", ""],
        ),
        (&["index", "--linger"], &["inf", "nan", "-1", "1e300", ""]),
        (
            &["search-service", "--encoder-idle"],
            &["inf", "nan", "-1", "1e300", ""],
        ),
        (
            &["search-service", "--idle-seconds"],
            &["inf", "nan", "-1", "1e300", ""],
        ),
        (
            &["count", "--time-limit"],
            &["inf", "nan", "-1", "1e300", ""],
        ),
        (
            &["search", "word", "-n"],
            &["inf", "nan", "-1", "1e300", ""],
        ),
        (&["search", "word", "--zgate"], &["inf", "nan", "1e999", ""]),
        (
            &["search", "word", "--word-weight"],
            &["inf", "nan", "1e999", ""],
        ),
    ];
    for (command, bad_values) in cases {
        for bad in *bad_values {
            let out = Command::new(env!("CARGO_BIN_EXE_search-anything-engine"))
                .args(*command)
                .arg(bad)
                .arg("--index")
                .arg(&index)
                .arg("--code-root")
                .arg(&code)
                .env("DIGUP_MODELS", dir.path().join("no-models"))
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert_eq!(
                out.status.code(),
                Some(2),
                "{command:?} {bad:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

/// `--linger=1e300` used to be read as a flag of an unknown name and ignored, so the number it carried was never
/// looked at. It is a usage error that names the form that works.
#[test]
fn the_equals_form_of_a_number_option_is_a_usage_error_not_a_flag_that_is_ignored() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    for option in [
        "--linger",
        "--wait-with-model",
        "--new-limit",
        "--memory-limit",
        "--threads",
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_search-anything-engine"))
            .arg("index-service")
            .arg("--index")
            .arg(dir.path().join("index"))
            .arg(format!("{option}=1e300"))
            .env("DIGUP_MODELS", dir.path().join("no-models"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // Closing the input is a stop: if the option were accepted the service would end at once, not hang.
        child.stdin.take().unwrap().flush().unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{option}=1e300");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(
            said.contains(&format!("{option} 1e300")),
            "{option}: {said}"
        );
    }
}
