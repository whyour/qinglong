//! Resolve the logical API key to an allowlisted child of this volume.
//! A custom prefix or venv must never cause removal of another installation.
use std::{env, io, path::Path};

pub(in crate::panel) fn cache_name(root: &Path, key: &str) -> io::Result<&'static str> {
    let prefix = env::var_os("PYTHON_HOME");
    resolve(root, key, prefix.as_deref().map(Path::new), env::var_os("PYTHON_VENV_DIR").is_some_and(|v| !v.is_empty()))
}

fn resolve(root: &Path, key: &str, prefix: Option<&Path>, venv: bool) -> io::Result<&'static str> {
    if key == "node" {
        return Ok("node");
    }
    if key == "python3" && !venv {
        let base = root.join("dep_cache");
        match prefix {
            None => return Ok("python3"),
            Some(p) => {
                for leaf in ["python3", "python3.12", "python3.14", "python3.15"] {
                    if p == base.join(leaf) {
                        return Ok(leaf);
                    }
                }
            }
        }
    }
    Err(io::Error::new(io::ErrorKind::InvalidInput, "unmanaged dependency prefix"))
}

#[test]
fn cleanup_only_targets_the_selected_runtime() {
    let root = Path::new("/ql/data");
    for leaf in ["python3", "python3.12", "python3.14", "python3.15"] {
        let prefix = root.join("dep_cache").join(leaf);
        assert_eq!(resolve(root, "python3", Some(&prefix), false).unwrap(), leaf);
        assert!(resolve(root, "python3", Some(&prefix), true).is_err());
    }
    for other in [
        "/tmp/python3",
        "/ql/data/dep_cache/../scripts",
        "/other/dep_cache/python3.12",
        "/ql/data/dep_cache/python3.14/extra",
        "/ql/data/dep_cache/python3.15/../python3",
        "/ql/data/dep_cache/python3.16",
    ] {
        assert!(resolve(root, "python3", Some(Path::new(other)), false).is_err());
    }
    assert!(resolve(root, "python3", None, true).is_err());
    assert_eq!(resolve(root, "node", None, true).unwrap(), "node");
}
