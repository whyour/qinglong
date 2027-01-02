//! No shell parsing of package specifications, paths or proxy settings.
use crate::panel::scripts::Directory;
use std::{
    env, fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

const PY_PROBE: &str = r#"from importlib.metadata import version,PackageNotFoundError
import importlib.util,sys
try:
 from packaging.requirements import Requirement
except ImportError:
 from pip._vendor.packaging.requirements import Requirement
r=Requirement(sys.argv[1])
if r.marker and not r.marker.evaluate():
 print('not applicable')
else:
 try:
  v=version(r.name)
 except PackageNotFoundError:
  if not (r.specifier or r.extras or r.url) and importlib.util.find_spec(r.name):
   print(r.name)
 else:
  if r.specifier.contains(v,prereleases=True):
   print(v)"#;

fn requirements(name: &str) -> bool {
    let s = name.to_ascii_lowercase();
    s.contains("requirements") && (s.ends_with(".txt") || s.ends_with(".in"))
}
fn project(name: &str) -> bool {
    name.ends_with("pyproject.toml")
}
pub(super) fn source(name: &str) -> bool {
    let s = name.to_ascii_lowercase();
    requirements(name)
        || project(name)
        || ["http://", "https://", "git+https://", "git+http://"]
            .iter()
            .any(|prefix| s.starts_with(prefix))
}

fn source_file(root: &Path, name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    let file = path.file_name()?;
    let parent = crate::panel::scripts::relative(path.parent()?.to_str()?)?;
    for base in ["scripts", "repo"] {
        let base = root.join(base);
        if let Ok(dir) = Directory::open(&base, &parent)
            && fs::symlink_metadata(dir.path().join(file)).is_ok_and(|v| v.is_file())
        {
            return Some(base.join(&parent).join(file));
        }
    }
    None
}

pub(super) fn valid(root: &Path, kind: i64, name: &str) -> bool {
    if name.is_empty() || name.starts_with('-') || name.chars().any(char::is_control) {
        return false;
    }
    match kind {
        0 => !name.chars().any(char::is_whitespace),
        1 => !(requirements(name) || project(name)) || source_file(root, name).is_some(),
        2 => {
            name.as_bytes()[0].is_ascii_alphanumeric()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"+_.-:=<>~@".contains(&c))
        }
        _ => false,
    }
}
fn venv() -> Option<PathBuf> {
    let dir = env::var_os("PYTHON_VENV_DIR").filter(|v| !v.is_empty())?;
    Some(
        PathBuf::from(env::var_os("QL_DIR")?)
            .join(dir)
            .join("bin/python3"),
    )
}

fn linux(program: &str) -> Command {
    if unsafe { libc::geteuid() } != 0 && env::var("QL_CONTAINER").as_deref() == Ok("true") {
        let mut c = Command::new("sudo");
        c.arg(program);
        c
    } else {
        Command::new(program)
    }
}

fn node_version(name: &str) -> (&str, &str) {
    match name.rsplit_once('@') {
        Some((package, version)) if !package.is_empty() => (package, version),
        _ => (name, ""),
    }
}
fn alpine() -> bool {
    Path::new("/etc/alpine-release").exists()
}

pub(super) fn probe(kind: i64, name: &str) -> Option<Command> {
    let mut cmd = match kind {
        0 => Command::new("pnpm"),
        1 if !source(name) => Command::new(venv().unwrap_or_else(|| "python3".into())),
        2 if alpine() => Command::new("apk"),
        2 => linux("dpkg-query"),
        _ => return None,
    };
    match kind {
        0 => cmd.args(["ls", "-g"]),
        1 => cmd.args(["-c", PY_PROBE, name]),
        _ if alpine() => cmd.args(["info", "-es", name]),
        _ => cmd.args(["-s", name]),
    };
    Some(cmd)
}
pub(super) fn installed(kind: i64, name: &str, out: &str) -> bool {
    match kind {
        0 => {
            let (base, version) = node_version(name);
            out.lines().any(|line| {
                let line = line.trim_start_matches([' ', '│', '├', '└', '─']);
                let Some(first) = line.split_whitespace().next() else {
                    return false;
                };
                (first == base && line.contains(version))
                    || first
                        .strip_prefix(base)
                        .and_then(|suffix| suffix.strip_prefix('@'))
                        .is_some_and(|v| !v.is_empty() && v.contains(version))
            })
        }
        1 => !out.trim().is_empty(),
        _ => {
            let (base, version) = name.split_once('=').unwrap_or((name, ""));
            !base.is_empty()
                && out.contains(version)
                && out.to_lowercase().contains(if alpine() {
                    "installed"
                } else {
                    "install ok installed"
                })
        }
    }
}

pub(super) fn change(
    root: &Path,
    kind: i64,
    name: &str,
    remove: bool,
    proxy: &str,
) -> Option<Command> {
    if !valid(root, kind, name) {
        return None;
    }
    let mut cmd = match kind {
        0 => {
            let mut c = Command::new("pnpm");
            if remove {
                c.args(["remove", "-g", "--", node_version(name).0]);
            } else {
                c.args(["add", "-g", name]);
            }
            c
        }
        1 => {
            let venv = venv();
            let mut c = if let Some(p) = &venv {
                let mut c = Command::new(p);
                c.args(["-m", "pip"]);
                c
            } else {
                Command::new("pip3")
            };
            c.arg(if remove { "uninstall" } else { "install" })
                .arg("--disable-pip-version-check");
            if venv.is_none() {
                c.arg("--root-user-action=ignore");
                if !remove
                    && let Ok(prefix) = env::var("PYTHON_HOME")
                    && !prefix.is_empty()
                {
                    c.arg(format!("--prefix={prefix}"));
                }
            }
            if remove {
                c.arg("-y");
            }
            if requirements(name) {
                c.arg("-r").arg(source_file(root, name)?);
            } else if remove && source(name) {
                return Some({
                    let mut c = Command::new("printf");
                    c.args([
                        "%s\\n",
                        "Remove installed Python distributions separately by package name.",
                    ]);
                    c
                });
            } else if project(name) {
                c.arg(source_file(root, name)?.parent()?);
            } else {
                let bare = name
                    .split(['[', '<', '>', '!', '=', '~', ';', '@'])
                    .next()?
                    .trim();
                if remove && bare.is_empty() {
                    return None;
                }
                c.arg("--").arg(if remove { bare } else { name });
            }
            c
        }
        2 if alpine() => {
            let mut c = Command::new("apk");
            if remove {
                c.args(["del", "--", name.split(['<', '>', '=', '~', '@']).next()?]);
            } else {
                c.args(["add", name]);
            }
            c
        }
        2 => {
            let mut c = linux("apt-get");
            c.env("DEBIAN_FRONTEND", "noninteractive")
                .args(["-o", "Acquire::Retries=2", "-o", "DPkg::Lock::Timeout=10"])
                .args([if remove { "remove" } else { "install" }, "-y", name]);
            c
        }
        _ => return None,
    };
    if !proxy.is_empty() {
        cmd.env("http_proxy", proxy).env("https_proxy", proxy);
    }
    Some(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn package_arguments() {
        let root = Path::new("/tmp");
        for (kind, name) in [
            (0, "--global"),
            (0, "a b"),
            (1, "../requirements.txt"),
            (2, "--option"),
            (2, "x;y"),
            (3, "foo"),
        ] {
            assert!(change(root, kind, name, false, "").is_none());
        }
        for (kind, name, expected) in [
            (0, "@org/module@1.2", "@org/module"),
            (1, "pkg[extra]>=2; python_version > '3'", "pkg"),
        ] {
            let c = change(root, kind, name, true, "").unwrap();
            assert_eq!(c.get_args().last().unwrap(), expected);
        }
        assert!(installed(0, "@org/module@1.2", "@org/module 1.2"));
        assert!(!installed(0, "pkg", "other-pkg 1.2"));
        assert!(probe(1, "git+https://example.invalid/repo").is_none());
    }
    #[test]
    fn only_regular_dependency_files() {
        let root = tempfile::tempdir().unwrap();
        let scripts = root.path().join("scripts");
        fs::create_dir(&scripts).unwrap();
        fs::write(scripts.join("requirements.txt"), "").unwrap();
        std::os::unix::fs::symlink("requirements.txt", scripts.join("requirements2.txt")).unwrap();
        assert!(valid(root.path(), 1, "requirements.txt"));
        assert!(!valid(root.path(), 1, "requirements2.txt"));
        assert!(!valid(root.path(), 1, "/requirements.txt"));
    }
}

#[test]
fn node_listing_handles_both_pnpm_formats() {
    assert!(installed(0, "pkg", "pkg 1.2.3"));
    assert!(installed(0, "@a/pkg@1.2.3", "└── @a/pkg@1.2.3"));
    assert!(!installed(0, "pkg", "├── pkg-extra@1.2.3"));
    assert!(!installed(0, "pkg@2.0.0", "├── pkg@1.2.3"));
}
