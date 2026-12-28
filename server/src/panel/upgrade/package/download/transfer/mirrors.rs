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

fn verify(key: &[u8], body: &[u8], signature: &[u8]) -> Result<()> {
    use ring::signature::{ED25519, UnparsedPublicKey};
    UnparsedPublicKey::new(&ED25519, key)
        .verify(body, signature)
        .map_err(|_| "invalid upgrade mirror signature".into())
}

pub(super) fn index(
    branch: &str,
    path: &Path,
    digest: Option<&str>,
    deadline: Instant,
) -> Result<String> {
    let key = if digest.is_none() {
        let pin = fs::read_to_string("/etc/qinglong/upgrade-ed25519.pub")
            .map_err(|_| "official index unavailable; no trusted mirror key")?;
        Some(data_encoding::HEXLOWER.decode(pin.trim().as_bytes())?)
    } else {
        None
    };
    let fetch = |url: &str, file: &Path, size| {
        let left = deadline.saturating_duration_since(Instant::now()).as_secs();
        if left == 0 {
            return Err("upgrade index timeout".into());
        }
        receive(url, file, size, None, left.min(4), "Accept: */*")
    };
    for root in roots(branch) {
        let tmp = tempfile::tempdir_in(path.parent().ok_or("invalid index destination")?)?;
        let body = tmp.path().join("latest.json");
        let hash = match fetch(&format!("{root}/latest.json"), &body, INDEX) {
            Ok(hash) => hash,
            Err(e) if unavailable(e.as_ref()) => continue,
            Err(e) => return Err(e),
        };
        if let Some(expected) = digest {
            if hash != expected {
                return Err("mirror index checksum mismatch".into());
            }
        } else if let Some(key) = &key {
            let sig = tmp.path().join("latest.sig");
            match fetch(&format!("{root}/latest.sig"), &sig, 64) {
                Ok(_) => verify(key, &fs::read(&body)?, &fs::read(sig)?)?,
                Err(e) if unavailable(e.as_ref()) => continue,
                Err(e) => return Err(e),
            }
        } else {
            return Err("untrusted mirror".into());
        }
        fs::rename(body, path)?;
        return Ok(hash);
    }
    Err("upgrade index unavailable".into())
}

#[test]
fn signature_covers_exact_bytes_and_pinned_key() {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let key = Ed25519KeyPair::from_seed_unchecked(&[1; 32]).unwrap();
    let signed = key.sign(b"index");
    assert!(verify(key.public_key().as_ref(), b"index", signed.as_ref()).is_ok());
    assert!(verify(key.public_key().as_ref(), b"changed", signed.as_ref()).is_err());
    assert!(verify(&[0; 32], b"index", signed.as_ref()).is_err());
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
