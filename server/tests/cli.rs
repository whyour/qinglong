//! Check that the packaged CLI and the library entry point agree across a process boundary.
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn cron_slots_keep_the_json_protocol_beyond_2038() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_qinglong-server"))
        .arg("--cron-slots")
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        serde_json::json!({"schedule":"0 * * * * *","after":2208988800000_i64,"count":2})
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let slots: Vec<i64> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(slots, [2208988860000, 2208988920000]);
}
