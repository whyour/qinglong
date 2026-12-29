//! Resolve the rolling channel through GitHub or a verified static replica. A bad response from the
//! release URL must never turn into permission to install another build.
use super::{INDEX, Result, channel, hex, receive};
use serde_json::Value;
use std::path::Path;

// The release contains every retained build. Bound decompression separately
// from latest.json, and keep at most one asset in memory while scanning.
const CATALOG: u64 = 8 << 20;
#[derive(serde::Deserialize)]
struct Catalog {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(deserialize_with = "latest")]
    assets: Value,
}
fn latest<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Value, D::Error> {
    struct Scan;
    impl<'de> serde::de::Visitor<'de> for Scan {
        type Value = Value;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an array of release assets")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Value, A::Error> {
            let mut selected = None;
            while let Some(item) = seq.next_element::<Value>()? {
                if item["name"] == "latest.json" && selected.replace(item).is_some() {
                    return Err(serde::de::Error::custom("duplicate preview index"));
                }
            }
            selected.ok_or_else(|| serde::de::Error::custom("missing preview index"))
        }
    }
    d.deserialize_seq(Scan)
}
const API: &str = "https://api.github.com/repos/whyour/qinglong/releases";

#[cfg(test)]
fn asset(release: &Value) -> Result<(u64, u64, &str)> {
    channel_asset(release, "rust")
}

fn channel_asset<'a>(release: &'a Value, branch: &str) -> Result<(u64, u64, &'a str)> {
    if release["tag_name"] != tag(branch)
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
        || item["browser_download_url"] != channel(branch)
        || assets.next().is_some()
    {
        return Err("unexpected preview index asset".into());
    }
    Ok((id, size, hash))
}

fn tag(branch: &str) -> String {
    format!("upgrade-rust-{}", if branch == "rust" { "preview" } else { branch })
}

pub(super) fn index(branch: &str, path: &Path) -> Result<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(29);
    let tmp = tempfile::tempdir_in(path.parent().ok_or("missing index directory")?)?;
    let direct = tmp.path().join("direct");
    match receive(&channel(branch), &direct, INDEX, None, 7, "Accept: */*") {
        Ok(hash) => {
            std::fs::rename(direct, path)?;
            return Ok(hash);
        }
        Err(e) if super::mirrors::network(e.as_ref())
            || (branch != "rust" && super::mirrors::unavailable(e.as_ref())) => (),
        Err(e) => return Err(e),
    }
    let metadata = tmp.path().join("release.json");
    match receive(
        &format!("{API}/tags/{}", tag(branch)),
        &metadata,
        CATALOG,
        None,
        6,
        "Accept: application/vnd.github+json",
    ) {
        Ok(_) => (),
        Err(e) if branch != "rust" && super::mirrors::unavailable(e.as_ref()) => {
            return super::mirrors::index(branch, path, None, deadline);
        }
        Err(e) => return Err(e),
    }
    let Catalog {
        tag_name,
        draft,
        prerelease,
        assets,
    } = serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(metadata)?))?;
    let release = serde_json::json!({"tag_name":tag_name,"draft":draft,"prerelease":prerelease,"assets":[assets]});
    let (id, size, expected) = channel_asset(&release, branch)?;
    for attempt in 0..2 {
        let body = tmp.path().join(format!("index-{attempt}"));
        let left = deadline.saturating_duration_since(std::time::Instant::now()).as_secs();
        if left == 0 {
            return Err("upgrade index timeout".into());
        }
        match receive(
            &format!("{API}/assets/{id}"),
            &body,
            size,
            None,
            left.min(if branch == "rust" { 10 } else { 6 }),
            "Accept: application/octet-stream",
        ) {
            Ok(digest) => {
                if digest != expected || body.metadata()?.len() != size {
                    return Err("upgrade index checksum mismatch".into());
                }
                std::fs::rename(body, path)?;
                return Ok(digest);
            }
            Err(e) if super::mirrors::unavailable(e.as_ref()) && branch != "rust" => {
                return super::mirrors::index(branch, path, Some(expected), deadline);
            }
            Err(e) if attempt == 0 && super::mirrors::network(e.as_ref()) => (),
            Err(e) => return Err(e),
        }
    }
    Err("upgrade index unavailable".into())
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
    assert!(serde_json::from_value::<Catalog>(duplicate).is_err());
    let mut history = valid.clone();
    for i in 0..4096 {
        history["assets"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":format!("other-{i}")}))
    }
    assert_eq!(
        serde_json::from_slice::<Catalog>(&serde_json::to_vec(&history).unwrap())
            .unwrap()
            .assets["id"],
        34
    );
    let mut stable = valid;
    stable["prerelease"] = json!(false);
    assert!(asset(&stable).is_err());
}
