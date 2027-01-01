//! N0c: independently exercise the real architecture checker with deliberate
//! violations. Synthetic fixtures are negative controls only; these tests do
//! not establish T3 gameplay or a release binary's provenance.

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;
use v5_contracts::verify_server_identity;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("verify directory")
        .parent()
        .expect("repository root")
        .to_path_buf()
}

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("arrow-v5-n0c-{}", Uuid::new_v4()));
        fs::create_dir(&path).expect("create isolated temporary fixture");
        Self(path)
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().expect("fixture parent")).expect("create fixture parent");
        fs::write(path, contents).expect("write fixture");
    }

    fn workspace() -> Self {
        let fixture = Self::new();
        fs::create_dir(fixture.0.join("abi")).expect("create fixture ABI directory");
        fs::copy(
            repo().join("abi/crate_dag.v5.json"),
            fixture.0.join("abi/crate_dag.v5.json"),
        )
        .expect("copy actual gate's DAG policy");
        fixture.write(
            "crates/arrow-game/src/lib.rs",
            "#![forbid(unsafe_code)]\n#![deny(clippy::disallowed_types)]\n",
        );
        fixture.write(
            "crates/arrow-engine/src/lib.rs",
            "#![deny(clippy::disallowed_types)]\n",
        );
        fixture.write("crates/arrow-server/src/main.rs", "fn main() {}\n");
        fixture.write("crates/arrow-game/clippy.toml", "");
        fixture.write("crates/arrow-engine/clippy.toml", "");
        fixture
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("N0c fixture cleanup failed at {:?}: {error}", self.0);
        }
    }
}

fn python_executable() -> &'static str {
    #[cfg(windows)]
    let candidates = ["python", "python3"];
    #[cfg(not(windows))]
    let candidates = ["python3", "python"];
    candidates
        .into_iter()
        .find(|candidate| {
            Command::new(candidate)
                .arg("--version")
                .output()
                .is_ok_and(|output| output.status.success())
        })
        .expect("N0c architecture checker requires a working python or python3 executable")
}

fn gate(root: &Path, skip_dag: bool) -> (Option<i32>, Value) {
    let mut cmd = Command::new(python_executable());
    cmd.arg(repo().join("tools/check_v5_architecture.py"))
        .arg("--root")
        .arg(root);
    if skip_dag {
        cmd.arg("--skip-dag");
    }
    let output = cmd.output().expect("execute actual architecture checker");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "gate did not emit JSON ({error}); exit {:?}; stdout {}; stderr {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        )
    });
    assert!(report["files_scanned"].as_u64().expect("file scan count") > 0);
    (output.status.code(), report)
}

fn assert_pass(root: &Path, skip_dag: bool) {
    let (code, report) = gate(root, skip_dag);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["ok"], true, "{report}");
    assert!(
        report["errors"]
            .as_array()
            .expect("errors array")
            .is_empty(),
        "{report}"
    );
}

fn assert_rejected(root: &Path, skip_dag: bool, path: &str, reason: &str) {
    let (code, report) = gate(root, skip_dag);
    assert_eq!(code, Some(1), "{report}");
    assert_eq!(report["ok"], false, "{report}");
    let errors = report["errors"].as_array().expect("errors array");
    assert_eq!(errors.len(), 1, "unrelated fixture errors: {report}");
    let error = errors[0].as_str().expect("diagnostic");
    assert!(
        error.contains(path) && error.contains(reason),
        "wrong rejection: expected {path:?} and {reason:?}, got {report}",
    );
}

fn reject_source(path: &str, source: &str, reason: &str) {
    let fixture = Sandbox::workspace();
    assert_pass(&fixture.0, true);
    fixture.write(path, source);
    assert_rejected(&fixture.0, true, path, reason);
}

#[test]
fn real_repository_passes_full_v5_gate() {
    assert_pass(&repo(), false);
}

#[test]
fn rejects_game_mutex_r2() {
    reject_source(
        "crates/arrow-game/src/bad.rs",
        "use std::sync::Mutex;\npub fn create() -> Mutex<u32> { Mutex::new(0) }\n",
        "R2 violation",
    );
}

#[test]
fn rejects_engine_state_cell_r2() {
    reject_source(
        "crates/arrow-engine/src/state/bad.rs",
        "use std::cell::Cell;\npub fn create() -> Cell<u32> { Cell::new(0) }\n",
        "R2 violation",
    );
}

#[test]
fn rejects_game_hashmap_r7() {
    reject_source(
        "crates/arrow-game/src/bad.rs",
        "use std::collections::HashMap;\npub fn create() -> HashMap<u32,u32> { HashMap::new() }\n",
        "R7 violation",
    );
}

#[test]
fn rejects_game_file_io_r4() {
    reject_source(
        "crates/arrow-game/src/bad.rs",
        "pub fn read(path: &str) -> std::io::Result<Vec<u8>> { std::fs::read(path) }\n",
        "R4 violation",
    );
}

#[test]
fn rejects_incomplete_implementation() {
    reject_source(
        "crates/arrow-engine/src/bad.rs",
        "pub fn work() -> u32 { todo!() }\n",
        "Anti-cheat violation: todo!/unimplemented!",
    );
}

#[test]
fn rejects_blanket_warning_suppression() {
    reject_source(
        "crates/arrow-engine/src/bad.rs",
        "#[allow(warnings)]\npub fn suppressed() -> u32 { 0 }\n",
        "Anti-cheat violation: #[allow(warnings)]",
    );
}

#[test]
fn rejects_boundary_allow_without_reason() {
    reject_source(
        "crates/arrow-engine/src/net/bad.rs",
        "#[allow(clippy::disallowed_types)]\npub fn framing() -> std::sync::Mutex<u32> { std::sync::Mutex::new(0) }\n",
        "missing `// R2 boundary:` comment",
    );
}

#[test]
fn permits_explicit_net_boundary_reason() {
    let fixture = Sandbox::workspace();
    let path = "crates/arrow-engine/src/net/ok.rs";
    fixture.write(
        path,
        "// R2 boundary: tcp framing\n#[allow(clippy::disallowed_types)]\npub fn framing() -> std::sync::Mutex<u32> { std::sync::Mutex::new(0) }\n",
    );
    assert_pass(&fixture.0, true);
}

#[test]
fn rejects_disallowed_internal_dag_edge() {
    let fixture = Sandbox::workspace();
    fixture.write(
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/arrow-game\", \"crates/arrow-engine\", \"crates/arrow-server\"]\n",
    );
    for name in ["arrow-game", "arrow-engine", "arrow-server"] {
        fixture.write(
            &format!("crates/{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        );
    }
    assert_pass(&fixture.0, false);
    fixture.write(
        "crates/arrow-game/Cargo.toml",
        "[package]\nname = \"arrow-game\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\narrow-engine = { path = \"../arrow-engine\" }\n",
    );
    assert_rejected(
        &fixture.0,
        false,
        "arrow-game -> arrow-engine",
        "DAG violation",
    );
}

// A real executed CLI fixture (not a server and not a build receipt) checks
// the verifier's acceptance/rejection machinery without requiring a separate
// worker-side cargo build. Control tests the actual arrow-server binary.
#[cfg(unix)]
fn identity_probe(fixture: &Sandbox, engine: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = fixture.0.join("identity-probe.sh");
    fixture.write(
        "identity-probe.sh",
        &format!("#!/bin/sh\n[ \"$1\" = --engine-id ] || exit 91\nprintf '%s\\n' '{engine}'\n"),
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).expect("make probe executable");
    path
}

#[cfg(windows)]
fn identity_probe(fixture: &Sandbox, engine: &str) -> PathBuf {
    let path = fixture.0.join("identity-probe.cmd");
    fixture.write(
        "identity-probe.cmd",
        &format!("@echo off\r\nif not \"%~1\"==\"--engine-id\" exit /b 91\r\necho {engine}\r\n"),
    );
    path
}

#[test]
fn identity_accepts_exact_engine_and_records_actual_digest_and_head() {
    use sha2::{Digest, Sha256};
    let fixture = Sandbox::new();
    let probe = identity_probe(&fixture, "arrow-engine");
    let observed = verify_server_identity(&probe, "arrow-engine").expect("exact matching CLI");
    assert_eq!(observed.engine_id, "arrow-engine");
    assert_eq!(observed.expected_engine, "arrow-engine");
    assert_eq!(
        observed.binary_path,
        probe.canonicalize().expect("probe path")
    );
    assert_eq!(
        observed.binary_sha256,
        hex::encode(Sha256::digest(
            fs::read(&probe).expect("actual binary bytes")
        ))
    );
    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo())
        .output()
        .expect("real repository HEAD");
    assert!(head.status.success());
    assert_eq!(
        observed.git_commit,
        String::from_utf8(head.stdout).expect("HEAD UTF-8").trim()
    );
}

#[test]
fn identity_rejects_wrong_engine() {
    let fixture = Sandbox::new();
    let probe = identity_probe(&fixture, "legacy-runtime");
    let error = verify_server_identity(probe, "arrow-engine").expect_err("wrong CLI identity");
    assert!(error.contains("identity mismatch"), "{error}");
    assert!(error.contains("legacy-runtime"), "{error}");
}

#[test]
fn identity_rejects_missing_executable() {
    let fixture = Sandbox::new();
    let missing = fixture.0.join("missing-executable");
    let error = verify_server_identity(missing, "arrow-engine").expect_err("missing binary");
    assert!(error.contains("missing executable"), "{error}");
}

#[test]
fn rejects_unreviewed_fatal_conversions_and_line_exemptions() {
    let path = "crates/arrow-engine/src/unchecked.rs";
    for call in [
        "EngineFault::InvariantFault(err.to_string())",
        "ActionFault::InvariantFault(\nformat!(\"{err}\"))",
        "invariant(err)",
    ] {
        reject_source(
            path,
            &format!("fn convert() {{ {call} }}"),
            "InvariantFault ratchet",
        );
    }
    for level in ["allow", "expect"] {
        reject_source(
            path,
            &format!("#[{level}(clippy::too_many_lines)]\nfn long() {{}}"),
            "too_many_lines exemption ratchet",
        );
    }
}
