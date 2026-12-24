//! Two official paths for the rolling preview index. A bad response from the
//! release URL must never turn into permission to install another build.
use super::{INDEX, Result, channel, hex, read_json, receive};
use serde_json::Value;
use std::path::Path;

const API: &str = "https://api.github.com/repos/whyour/qinglong/releases";

fn asset(release: &Value) -> Result<(u64, u64, &str)> {
    if release["tag_name"] != "upgrade-rust-preview"
        || release["draft"] != false
        || release["prerelease"] != true
    {
        return Err("unexpected preview release".into());
    }
    let mut assets = release["assets"]
        .as_array()
        .ok_or("missing release assets")?
        .iter()
        .filter(|a| a["name"] == "latest.json");
    let item = assets.next().ok_or("missing preview index")?;
    let hash = item["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
        .ok_or("missing index digest")?;
    let id = item["id"].as_u64().ok_or("invalid asset id")?;
    let size = item["size"].as_u64().ok_or("invalid index size")?;
    if id == 0
        || !(1..=INDEX).contains(&size)
        || !hex(&Value::from(hash), 64)
        || item["state"] != "uploaded"
        || item["browser_download_url"] != channel("rust")
        || assets.next().is_some()
    {
        return Err("unexpected preview index asset".into());
    }
    Ok((id, size, hash))
}

pub(super) fn index(path: &Path) -> Result<String> {
    // Total curl budget is 26s, within the original 30s. Never switch sources
    // on a certificate error, HTTP rejection, invalid JSON or invalid binding.
    let url = channel("rust");
    match receive(&url, path, INDEX, None, 9, "Accept: */*") {
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotConnected) =>
        {
            eprintln!("Preview index transport unavailable, checking the release API");
        }
        other => return other,
    }
    // Use a separate temporary file so a partial direct transfer cannot be
    // parsed as the API response. All URLs are constructed here.
    let tmp = tempfile::tempdir_in(path.parent().ok_or("missing index directory")?)?;
    let metadata = tmp.path().join("release.json");
    receive(
        &format!("{API}/tags/upgrade-rust-preview"),
        &metadata,
        INDEX,
        None,
        7,
        "Accept: application/vnd.github+json",
    )?;
    let release: Value = read_json(&metadata, INDEX)?;
    let (id, size, expected) = asset(&release)?;
    let body = tmp.path().join("latest.json");
    let digest = receive(
        &format!("{API}/assets/{id}"),
        &body,
        size,
        None,
        10,
        "Accept: application/octet-stream",
    )?;
    if digest != expected || body.metadata()?.len() != size {
        return Err("preview index checksum mismatch".into());
    }
    std::fs::rename(body, path)?;
    Ok(digest)
}

#[test]
fn only_the_exact_uploaded_preview_index_is_accepted() {
    use serde_json::json;
    let entry = json!({"id":34,"name":"latest.json","size":10,"state":"uploaded","digest":format!("sha256:{}", "a".repeat(64)), "browser_download_url":channel("rust")});
    let valid =
        json!({"tag_name":"upgrade-rust-preview","draft":false,"prerelease":true,"assets":[entry]});
    assert_eq!(asset(&valid).unwrap().0, 34);
    for (key, replacement) in [
        ("digest", json!("sha256:bad")),
        ("size", json!(INDEX + 1)),
        ("browser_download_url", json!(channel("master"))),
        ("state", json!("open")),
    ] {
        let mut value = valid.clone();
        value["assets"][0][key] = replacement;
        assert!(asset(&value).is_err());
    }
    let mut duplicate = valid.clone();
    duplicate["assets"].as_array_mut().unwrap().push(entry);
    assert!(asset(&duplicate).is_err());
    let mut stable = valid;
    stable["prerelease"] = json!(false);
    assert!(asset(&stable).is_err());
}
