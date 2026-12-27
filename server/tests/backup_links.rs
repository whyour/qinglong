#[test]
fn backup_link_boundaries() {
    let status = std::process::Command::new("python3")
        .args(["-I", "tests/backup_links.py"])
        .status()
        .expect("python3 is required for backup and restore");
    assert!(status.success());
}
