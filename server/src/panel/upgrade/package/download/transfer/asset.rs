//! On a transport failure, resolve the already validated official asset once.
//! Never re-read latest.json or let an API result select a different package.
use super::{Result, receive, transfer_error};
use serde::Deserialize;
use std::process::{Command, Stdio};
use std::time::Instant;

const BASE: &str = "https://github.com/whyour/qinglong/releases/download/";
const API: &str = "https://api.github.com/repos/whyour/qinglong/releases";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}

fn identity(url: &str) -> Result<(&str, &str)> {
    let (tag, name) = url
        .strip_prefix(BASE)
        .and_then(|s| s.split_once('/'))
        .ok_or("invalid release asset")?;
    if !tag.starts_with("upgrade-rust-")
        || !name.starts_with("qinglong-")
        || !name.ends_with(".tar.gz")
        || !tag
            .bytes()
            .chain(name.bytes())
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
    {
        return Err("invalid official package URL".into());
    }
    Ok((tag, name))
}

fn select(release: Release, url: &str, size: u64, hash: &str) -> Result<u64> {
    let (tag, name) = identity(url)?;
    let mut found = release.assets.iter().filter(|a| a.name == name);
    let asset = found.next().ok_or("官方升级包已变更，请重新检查更新")?;
    if release.draft
        || release.tag_name != tag
        || found.next().is_some()
        || asset.id == 0
        || asset.browser_download_url != url
        || asset.state != "uploaded"
        || asset.size != size
        || asset
            .digest
            .as_deref()
            .and_then(|s| s.strip_prefix("sha256:"))
            != Some(hash)
    {
        return Err("官方升级包与索引不匹配，已停止下载".into());
    }
    Ok(asset.id)
}

pub(super) fn delivery_url(value: &str) -> bool {
    value.starts_with("https://release-assets.githubusercontent.com/")
        && value.len() <= 8192
        && value
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\' | b'#'))
}

pub(super) fn resolve(url: &str, size: u64, hash: &str, until: Instant) -> Result<String> {
    let (tag, _) = identity(url)?;
    let seconds = || -> Result<u64> {
        let left = until.saturating_duration_since(Instant::now()).as_secs();
        if left == 0 {
            return Err("升级包下载超时".into());
        }
        Ok(left.min(30))
    };
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("release.json");
    receive(
        &format!("{API}/tags/{tag}"),
        &path,
        8 << 20,
        None,
        seconds()?,
        "Accept: application/vnd.github+json",
    )?;
    let release = serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(path)?))?;
    let id = select(release, url, size, hash)?;
    // Request the redirect only once per job, not once per range. Its signed
    // URL must stay out of argv, logs, status responses and the parts cache.
    let out = Command::new("curl")
        .args([
            "--disable",
            "--globoff",
            "--silent",
            "--fail",
            "--proto",
            "=https",
            "--user-agent",
            "qinglong-server",
            "--header",
            "Accept: application/octet-stream",
            "--connect-timeout",
            "10",
            "--max-time",
            &seconds()?.to_string(),
            "--range",
            "0-0",
            "--max-filesize",
            "65536",
            "--output",
            "/dev/null",
            "--write-out",
            "%{http_code} %{redirect_url}",
            "--url",
            &format!("{API}/assets/{id}"),
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(transfer_error(out.status.code(), false));
    }
    let reply = std::str::from_utf8(&out.stdout)?;
    let target = reply
        .strip_prefix("302 ")
        .filter(|s| delivery_url(s))
        .ok_or("官方升级包下载地址无效")?;
    Ok(target.to_owned())
}

#[test]
fn exact_asset_is_required_even_when_the_release_changes() {
    use serde_json::json;
    let url = format!("{BASE}upgrade-rust-preview/qinglong-123-linux-x64-musl-42-1.tar.gz");
    let asset = json!({"name":identity(&url).unwrap().1,"id":42,"size":20,"state":"uploaded","digest":"sha256:abc","browser_download_url":url});
    let doc = json!({"tag_name":"upgrade-rust-preview","draft":false,"assets":[asset]});
    let check = |v| select(serde_json::from_value(v).unwrap(), &url, 20, "abc");
    assert_eq!(check(doc.clone()).unwrap(), 42);
    for (k, v) in [
        ("digest", json!(null)),
        ("digest", json!("sha256:other")),
        ("state", json!("new")),
        ("size", json!(19)),
        ("id", json!(0)),
        ("name", json!("other")),
        ("browser_download_url", json!("https://example.invalid")),
    ] {
        let mut bad = doc.clone();
        bad["assets"][0][k] = v;
        assert!(check(bad).is_err());
    }
    for (k, v) in [
        ("tag_name", json!("upgrade-rust-develop")),
        ("draft", json!(true)),
        ("assets", json!([asset, asset])),
    ] {
        let mut bad = doc.clone();
        bad[k] = v;
        assert!(check(bad).is_err());
    }
    assert!(identity(&url.replace("preview", "preview/..")).is_err());
}

#[test]
fn only_the_release_delivery_origin_can_supply_a_curl_url() {
    let good = "https://release-assets.githubusercontent.com/object?sig=tmp";
    assert!(delivery_url(good));
    for bad in [
        "https://release-assets.githubusercontent.com.example.org/x",
        "https://release-assets.githubusercontent.com@example.org/x",
        "http://release-assets.githubusercontent.com/x",
        &format!("{good}\noutput=x"),
        &format!("{good}\""),
        &format!("{good}\\"),
    ] {
        assert!(!delivery_url(bad));
    }
}
