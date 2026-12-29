//! Static mirrors are byte transports. They cannot choose another package,
//! supply an executable URL, or bootstrap trust in their own public key.
use super::{INDEX, Result, receive};
use std::{fs, path::Path, time::Instant};

pub(super) fn roots(branch: &str) -> [String; 2] {
    [
        format!("https://gitee.com/whyour/qinglong-static/raw/upgrade-rust-{branch}"),
        format!("https://gitlab.com/whyour/qinglong-static/-/raw/upgrade-rust-{branch}"),
    ]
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
    let mut stale = false;
    for (i, root) in roots(branch).into_iter().enumerate() {
        let left = deadline.saturating_duration_since(Instant::now()).as_secs();
        if left == 0 {
            return Err("upgrade index timeout".into());
        }
        // Share the remaining channel deadline. Reserve time for GitLab
        // when Gitee stalls, and allow slow TLS handshakes on either site.
        let budget = if i == 0 { left.div_ceil(2).min(7) } else { left };
        let tmp = tempfile::tempdir_in(path.parent().ok_or("invalid index destination")?)?;
        let body = tmp.path().join("latest.json");
        let hash = match receive(&format!("{root}/latest.json"), &body, INDEX, None, budget, "Accept: */*") {
            Ok(hash) => hash,
            Err(e) if unavailable(e.as_ref()) => continue,
            Err(e) => return Err(e),
        };
        if digest.is_some_and(|expected| hash != expected) {
            stale = true;
            continue;
        }
        fs::rename(body, path)?;
        return Ok(hash);
    }
    if stale {
        return Err("mirror index checksum mismatch".into());
    }
    Err("upgrade index unavailable".into())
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

pub(super) fn segments(url: &str, cache: &Path, official: bool) -> std::collections::VecDeque<String> {
    let mut out = std::collections::VecDeque::new();
    if !official {
        return out;
    }
    let branch = match url.strip_prefix("https://github.com/whyour/qinglong/releases/download/upgrade-rust-") {
        Some(s) if s.starts_with("develop/") => "develop",
        Some(s) if s.starts_with('v') => "master",
        _ => return out,
    };
    if let Some(hash) = cache.file_name().and_then(|s| s.to_str())
        && super::hex(&serde_json::json!(hash), 64)
    {
        for root in roots(branch) {
            out.push_back(format!("{root}/{hash}"));
        }
    }
    out
}

#[test]
fn replicas_are_limited_to_verified_channels() {
    let cache = std::path::PathBuf::from("a".repeat(64));
    let base = "https://github.com/whyour/qinglong/releases/download/upgrade-rust-";
    for (tag, branch) in [("develop","develop"),("v2.25.0","master")] {
        let url = format!("{base}{tag}/bundle.tar.gz");
        let sources = segments(&url,&cache,true);
        assert_eq!(sources.len(),2);
        assert!(sources.iter().all(|s| s.ends_with(&format!("upgrade-rust-{branch}/{}", cache.display()))));
        assert!(segments(&url,&cache,false).is_empty());
    }
    assert!(segments(&format!("{base}preview/bundle"),&cache,true).is_empty());
    assert!(segments("https://example.org/bundle",&cache,true).is_empty());
}
