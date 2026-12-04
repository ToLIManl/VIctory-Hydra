#![cfg(windows)]

use std::fs;
use std::path::Path;
use std::process::Command;

const SUMMARY: &str = "GPU (8GB) | 16T CPU | 32GB RAM | C: SSD -> VRAMWin=4096MB!";
const STREAMLINE_DIR: &str = r"D:\sentinel!EXPAND_ME!\sdk";

#[test]
fn autotune_summary_with_pipes_and_bang_survives_the_launcher_banner() {
    let launcher = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("Play-VIctory.cmd")
        .canonicalize()
        .unwrap();
    let source = fs::read_to_string(&launcher).unwrap();
    assert!(
        source.contains("if defined VICTORY_AUTOTUNE_SUMMARY"),
        "the launcher no longer has the Auto-Tune summary line this test exercises"
    );

    let tmp = tempfile::tempdir().unwrap();
    fs::copy(&launcher, tmp.path().join("Play-VIctory.cmd")).unwrap();
    fs::write(tmp.path().join("game_scarlett_master.exe"), b"").unwrap();
    let system_root = std::env::var_os("SystemRoot")
        .unwrap_or_else(|| std::ffi::OsString::from(r"C:\Windows"));
    let runner = Path::new(&system_root).join("System32").join("whoami.exe");
    assert!(runner.is_file(), "Windows whoami.exe is needed as a harmless valid runner");

    let mut command = Command::new("cmd.exe");
    command
        .arg("/c")
        .arg(tmp.path().join("Play-VIctory.cmd"))
        .current_dir(tmp.path())
        .env("LOCALAPPDATA", tmp.path().join("local-app-data"));
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"VICTORY_") {
            command.env_remove(key);
        }
    }
    let output = command
        .env("VICTORY_RUNNER", &runner)
        .env("VICTORY_AUTOTUNE_SUMMARY", SUMMARY)
        .env("VICTORY_STREAMLINE_DIR", STREAMLINE_DIR)
        .env("EXPAND_ME", "SHOULD_NOT_APPEAR")
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}");
    let expected = format!("AutoTune: {SUMMARY}");
    assert!(
        combined.contains(&expected),
        "the complete Auto-Tune summary was not displayed\nstatus: {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    assert!(
        combined.contains("DLSS SDK:"),
        "the launcher did not continue past the Auto-Tune summary\nstatus: {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    let expected_streamline = format!("DLSS SDK: {STREAMLINE_DIR}");
    assert!(
        combined.contains(&expected_streamline),
        "the literal exclamation marks in the SDK path were not preserved\nstatus: {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    assert!(
        !combined.contains("SHOULD_NOT_APPEAR"),
        "delayed expansion stayed enabled after the Auto-Tune summary\nstatus: {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    assert!(
        !combined.contains("16T is not recognized") && !combined.contains("'16T' is not recognized"),
        "cmd.exe parsed the summary as commands\nstatus: {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
}
