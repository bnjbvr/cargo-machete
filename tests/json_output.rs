//! Regression tests for the `--json` output shape.

use std::process::{Command, Output};

use serde_json::Value;

fn run_json(paths: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cargo-machete"))
        .arg("--json")
        .args(paths)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo-machete must run")
}

fn parse_single_document(output: &Output) -> Value {
    let stdout = String::from_utf8(output.stdout.clone()).expect("stdout must be UTF-8");
    serde_json::from_str(&stdout)
        .unwrap_or_else(|err| panic!("stdout must be one JSON document ({err}): {stdout:?}"))
}

#[test]
fn one_document_covers_every_path_with_unused_dependencies() {
    let output = run_json(&[
        "integration-tests/just-unused",
        "integration-tests/multi-key-dep",
    ]);
    assert_eq!(output.status.code(), Some(1));

    let document = parse_single_document(&output);
    let crates = document["crates"]
        .as_array()
        .expect("the document has a crates array");
    assert_eq!(crates.len(), 2);
    assert_eq!(crates[0]["package_name"], "just-unused");
    assert_eq!(crates[0]["unused"], serde_json::json!(["log"]));
    assert_eq!(crates[1]["package_name"], "multi-key-dep");
    assert_eq!(crates[1]["unused_build"], serde_json::json!(["rand"]));
}

#[test]
fn a_clean_path_does_not_add_a_stray_empty_document() {
    let output = run_json(&[
        "integration-tests/just-unused",
        "integration-tests/with-bench",
    ]);
    assert_eq!(output.status.code(), Some(1));

    let document = parse_single_document(&output);
    let crates = document["crates"]
        .as_array()
        .expect("the document has a crates array");
    assert_eq!(crates.len(), 1);
    assert_eq!(crates[0]["package_name"], "just-unused");
}

#[test]
fn no_unused_dependencies_prints_one_empty_object() {
    let output = run_json(&[
        "integration-tests/with-bench",
        "integration-tests/with-bench",
    ]);
    assert_eq!(output.status.code(), Some(0));

    let document = parse_single_document(&output);
    assert_eq!(document, serde_json::json!({}));
}
