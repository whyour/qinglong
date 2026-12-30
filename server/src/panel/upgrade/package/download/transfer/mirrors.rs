//! GitLab serves the same channel index and content-addressed archives as GitHub.
//! Neither the index nor a redirect can set an arbitrary mirror root.
use super::{INDEX, Result, receive};
use std::{fs, path::Path, time::Instant};

pub(super) const REGISTRY: &str =
    "https://gitlab.com/api/v4/projects/39895802/packages/generic/qinglong-upgrades/";

pub(super) fn roots(branch: &str) -> String {
    format!("https://gitlab.com/whyour/qinglong/-/raw/upgrade-rust-{branch}")
}

pub(super) fn network(e: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| {
            matches!(
                e.kind(),
                std::io::ErrorKind::NotConnected | std::io::ErrorKind::WouldBlock
            )
        })
}

pub(super) fn index(
    branch: &str,
    path: &Path,
    digest: Option<&str>,
    deadline: Instant,
) -> Result<String> {
    // Only the two official channels have independently trusted HTTPS replicas.
    // A known release digest stays binding, including while a mirror is syncing.
    if !matches!(branch, "develop" | "master") {
        return Err("unknown mirror channel".into());
    }
    let left = deadline.saturating_duration_since(Instant::now()).as_secs();
    if left == 0 {
        return Err("upgrade index timeout".into());
    }
    let tmp = tempfile::tempdir_in(path.parent().ok_or("invalid index destination")?)?;
    let body = tmp.path().join("latest.json");
    let hash = receive(
        &format!("{}/latest.json", roots(branch)),
        &body, INDEX, None, left, "Accept: */*",
    )?;
    if digest.is_some_and(|expected| hash != expected) {
        return Err("mirror index checksum mismatch".into());
    }
    fs::rename(body, path)?;
    Ok(hash)
}

#[test]
fn only_published_channels_can_use_replicas() {
    for branch in ["rust", "preview", "develop/other", ""] {
        let err = index(branch, Path::new("unused"), None, Instant::now()).unwrap_err();
        assert_eq!(err.to_string(), "unknown mirror channel");
    }
}

pub(super) fn unavailable(e: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    network(e) || e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

pub(super) fn segments(url: &str, cache: &Path, official: bool) -> Option<String> {
    let path = url.strip_prefix("https://github.com/whyour/qinglong/releases/download/upgrade-rust-")?;
    let (tag, _) = path.split_once('/')?;
    let hash = cache.file_name()?.to_str()?;
    (official && (tag == "develop" || tag.starts_with('v')) && super::hex(&serde_json::json!(hash), 64))
        .then(|| format!("{REGISTRY}{hash}/bundle.tar.gz"))
}

#[test]
fn replicas_are_limited_to_verified_channels() {
    let cache = std::path::PathBuf::from("a".repeat(64));
    let base = "https://github.com/whyour/qinglong/releases/download/upgrade-rust-";
    for (tag, branch) in [("develop", "develop"), ("v2.25.0", "master")] {
        let url = format!("{base}{tag}/bundle.tar.gz");
        assert_eq!(roots(branch), format!("https://gitlab.com/whyour/qinglong/-/raw/upgrade-rust-{branch}"));
        assert_eq!(segments(&url, &cache, true), Some(format!("{REGISTRY}{}/bundle.tar.gz", cache.display())));
        assert!(segments(&url, &cache, false).is_none());
        assert!(segments(&url, Path::new("bad"), true).is_none());
    }
    assert!(segments(&format!("{base}preview/bundle"), &cache, true).is_none());
    assert!(segments("https://example.org/bundle", &cache, true).is_none());
}
