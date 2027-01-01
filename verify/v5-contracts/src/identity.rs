//! Fail-closed executable identity checks for independent T3 observations.

use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Identity observed from the actual executable, not Cargo feature defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineIdentity {
    pub engine_id: String,
    pub binary_path: PathBuf,
    pub binary_sha256: String,
    pub git_commit: String,
    pub expected_engine: String,
}

fn binary_digest(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|e| format!("cannot read executable {}: {e}", path.display()))?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err(format!("not a regular executable file: {}", path.display()));
    }
    let mut sha = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        sha.update(&buffer[..n]);
    }
    Ok(hex::encode(sha.finalize()))
}

fn source_head() -> Result<String, String> {
    // Anchor to the checkout that compiled this harness, never the caller's
    // arbitrary current directory or the binary's output directory.
    let output = Command::new("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .map_err(|e| format!("git rev-parse failed: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git rev-parse failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let commit = std::str::from_utf8(&output.stdout)
        .map_err(|e| format!("git commit is not UTF-8: {e}"))?
        .trim();
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid git commit SHA: {commit:?}"));
    }
    Ok(commit.to_owned())
}

// Windows cmd.exe cannot launch a .cmd script using a verbatim drive path.
// Strip only that drive prefix for spawning; the canonical path remains the
// digest and identity subject, including both before/after digest checks.
#[cfg(windows)]
fn executable_path_for_spawn(path: &Path) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.len() >= 7
        && wide.starts_with(&[
            u16::from(b'\\'),
            u16::from(b'\\'),
            u16::from(b'?'),
            u16::from(b'\\'),
        ])
        && u8::try_from(wide[4]).is_ok_and(|letter| letter.is_ascii_alphabetic())
        && wide[5] == u16::from(b':')
        && wide[6] == u16::from(b'\\')
    {
        PathBuf::from(OsString::from_wide(&wide[4..]))
    } else {
        path.to_path_buf()
    }
}

#[cfg(not(windows))]
fn executable_path_for_spawn(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// Run the requested binary's identity CLI and record its SHA-256 and source
/// checkout HEAD. Failure, missing executable, invalid output, or a changed
/// binary/HEAD is an error. These are observations, not proof that the binary
/// was built from that HEAD; Control must associate the trusted build receipt
/// (including features and build options) before any ledger promotion.
pub fn verify_server_identity(
    binary_path: impl AsRef<Path>,
    expected_engine: &str,
) -> Result<EngineIdentity, String> {
    if expected_engine.is_empty()
        || expected_engine.trim() != expected_engine
        || expected_engine.contains(char::is_whitespace)
    {
        return Err("invalid expected engine identity".to_owned());
    }
    let binary_path = binary_path
        .as_ref()
        .canonicalize()
        .map_err(|e| format!("missing executable {}: {e}", binary_path.as_ref().display()))?;
    let binary_sha256 = binary_digest(&binary_path)?;
    let git_commit = source_head()?;
    let exec_path = executable_path_for_spawn(&binary_path);
    let output = Command::new(&exec_path)
        .arg("--engine-id")
        .output()
        .map_err(|e| format!("cannot execute {} --engine-id: {e}", binary_path.display()))?;
    if !output.status.success() {
        return Err(format!(
            "--engine-id failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    let stdout = std::str::from_utf8(&output.stdout)
        .map_err(|e| format!("engine identity is not UTF-8: {e}"))?;
    let engine_id = stdout
        .strip_suffix("\r\n")
        .or_else(|| stdout.strip_suffix('\n'))
        .unwrap_or(stdout);
    if engine_id != expected_engine {
        return Err(format!(
            "engine identity mismatch: expected {expected_engine:?}, observed {engine_id:?}"
        ));
    }
    if binary_digest(&binary_path)? != binary_sha256 {
        return Err("executable changed during identity verification".to_owned());
    }
    if source_head()? != git_commit {
        return Err("source HEAD changed during identity verification".to_owned());
    }
    Ok(EngineIdentity {
        engine_id: engine_id.to_owned(),
        binary_path,
        binary_sha256,
        git_commit,
        expected_engine: expected_engine.to_owned(),
    })
}
