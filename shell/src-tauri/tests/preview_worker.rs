//! The preview's worker program, started as the shell starts it, spoken to as the shell speaks to it. (This file also makes
//! cargo build the program before the unit tests run, and they start it too.)
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn the_worker_says_ready_answers_a_request_and_ends_when_stdin_closes() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_digup-shell"))
        .arg("--preview-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the worker starts");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut out = BufReader::new(child.stdout.take().expect("stdout"));
    let mut line = String::new();
    out.read_line(&mut line).expect("ready line");
    assert!(line.contains("ready"), "{line}");
    let request = r#"{"id":7,"name":"a.rs","text":"fn a() {}\n","encoding":"utf-8","truncated":false,"around":null,"format":false,"budget_ms":1000}"#;
    writeln!(stdin, "{request}").expect("send");
    line.clear();
    out.read_line(&mut line).expect("answer line");
    assert!(line.contains(r#""id":7"#) && line.contains(r#""language":"Rust""#) && line.contains(r#""highlighted":true"#), "{line}");
    drop(stdin);
    assert!(child.wait().expect("exit").success());
}
