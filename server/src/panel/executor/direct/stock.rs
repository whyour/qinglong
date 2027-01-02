//! Only optimize the standard Linux image. Files replaced during a live
//! upgrade disable the shortcut until the next scheduler start.
use ring::digest::{Context, SHA256};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
};

const SHELL_DIGEST: &str = "81038a25db8267c94ec03a1246b576442e4f816a819dcd7f003b07b3354fd7b6";
const SHELL: &[&str] = &[
    "/ql/shell/task.sh",
    "/ql/shell/share.sh",
    "/ql/shell/task-timeout.sh",
    "/ql/shell/api.sh",
    "/ql/shell/lang/zh.sh",
    "/ql/shell/lang/en.sh",
    "/ql/shell/node_path_cache.sh",
    "/ql/shell/otask.sh",
];
const CLI: &str = "/usr/local/lib/node_modules/pnpm/bin/pnpm.cjs";
const DIST: &str = "/usr/local/lib/node_modules/pnpm/dist/pnpm.cjs";
pub(crate) const STAMP: &str = "_QL_SUPERVISOR_BUNDLE";

fn stamp() -> Option<String> {
    let mut hash = Context::new(&SHA256);
    for path in SHELL.iter().copied().chain([CLI, DIST]) {
        let m = fs::symlink_metadata(path).ok()?;
        if !m.is_file() {
            return None;
        }
        for value in [
            m.dev(),
            m.ino(),
            m.len(),
            m.ctime() as u64,
            m.ctime_nsec() as u64,
        ] {
            hash.update(&value.to_le_bytes());
        }
    }
    Some(data_encoding::HEXLOWER.encode(hash.finish().as_ref()))
}

fn regular(path: &str) -> Option<fs::File> {
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    f.metadata().ok()?.is_file().then_some(f)
}

fn verified(paths: &[&str], expected: &str) -> Option<()> {
    let mut hash = Context::new(&SHA256);
    let mut buf = [0; 16384];
    for path in paths {
        let mut file = regular(path)?;
        let mut remaining = 16 << 20;
        loop {
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            if n > remaining {
                return None;
            }
            remaining -= n;
            hash.update(&buf[..n]);
        }
    }
    (data_encoding::HEXLOWER.encode(hash.finish().as_ref()) == expected).then_some(())
}

// Hash once outside SQLite transactions. These are the same pnpm 10.34.11
// release inputs checked in node_path_cache.sh. Recheck metadata per run.
pub(crate) fn bundle() -> Option<String> {
    if env::var("QL_RUST_DIRECT").as_deref() == Ok("0")
        || env::var("QL_RUST_PANEL").as_deref() != Ok("1")
        || env::var("QL_CONTAINER").as_deref() != Ok("true")
        || env::var_os(STAMP).is_some()
        || env::current_dir().ok()? != Path::new("/ql")
    {
        return None;
    }
    let initial = stamp()?;
    verified(SHELL, SHELL_DIGEST)?;
    verified(
        &[CLI],
        "b276da51dc8ca5b0d3ee3371695b50fc8b3244b281b091c63a3f082a88dadeb9",
    )?;
    verified(
        &[DIST],
        "82725b26b506c05fd95d400e21e4078775a1fedb9782a350491c0e48767ee8bf",
    )?;
    (stamp()? == initial).then_some(initial)
}

fn absent(path: &str) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn contents(path: &str) -> Option<String> {
    if absent(path) {
        return Some(String::new());
    }
    let mut text = String::new();
    regular(path)?.take(65537).read_to_string(&mut text).ok()?;
    (text.len() <= 65536 && !text.contains(['\r', '\0'])).then_some(text)
}

pub(super) fn executable(name: &str) -> Option<PathBuf> {
    for dir in env::split_paths(&env::var_os("PATH")?) {
        if !dir.is_absolute() {
            return None;
        }
        let candidate = dir.join(name);
        if let Ok(meta) = candidate.metadata() {
            if meta.is_file() {
                return (meta.mode() & 0o111 != 0).then_some(candidate);
            }
        }
    }
    None
}

// Keep the two layouts in sync with shell/node_path_cache.sh.
fn stock_node(path: &Path) -> bool {
    (path == Path::new("/usr/local/bin/node")
        || (path == Path::new("/usr/bin/node")
            && absent("/usr/local/bin/node")
            && fs::symlink_metadata("/etc/alpine-release").is_ok_and(|m| m.is_file())))
        && fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
}

fn stock() -> Option<()> {
    let home = env::var("HOME").ok()?;
    if !matches!(home.as_str(), "/root" | "/home/qinglong")
        || env::var("QL_DIR").as_deref() != Ok("/ql")
        || env::var("QL_DATA_DIR").as_deref() != Ok("/ql/data")
        || env::var("PNPM_HOME").as_deref() != Ok("/ql/data/dep_cache/node")
        || env::var("QL_NODE_PATH_CACHE").as_deref() == Ok("0")
        || env::current_dir().ok()? != Path::new("/ql")
        || env::vars_os().any(|(k, _)| {
            let key = k.to_string_lossy();
            let upper = key.to_ascii_uppercase();
            key.starts_with("BASH_FUNC_")
                || upper.starts_with("NPM_CONFIG_")
                || (upper.starts_with("PNPM_") && key != "PNPM_HOME")
                || matches!(
                    key.as_ref(),
                    "NODE_OPTIONS"
                        | "XDG_CONFIG_HOME"
                        | "BASH_ENV"
                        | "ENV"
                        | "SHELLOPTS"
                        | "BASHOPTS"
                        | "CDPATH"
                        | "POSIXLY_CORRECT"
                        | "MANUAL"
                        | "task_before"
                        | "task_after"
                        | "work_dir"
                        | "max_time"
                        | "show_log"
                        | "CommandTimeoutTime"
                        | "RandomDelay"
                        | "log_name"
                )
        })
        || executable("task")?.canonicalize().ok()? != Path::new(SHELL[0])
        || executable("pnpm")? != Path::new("/usr/local/bin/pnpm")
        || fs::canonicalize("/usr/local/bin/pnpm").ok()? != Path::new(CLI)
        || !stock_node(&executable("node")?)
        || ![
            "/.npmrc",
            "/pnpm-workspace.yaml",
            "/ql/pnpm-workspace.yaml",
            "/etc/npmrc",
            "/usr/local/etc/npmrc",
            "/usr/local/lib/node_modules/pnpm/npmrc",
            &format!("{home}/.npmrc"),
            &format!("{home}/.config/pnpm/rc"),
        ]
        .into_iter()
        .all(absent)
        || (!absent("/ql/.npmrc") && contents("/ql/.npmrc")? != "strict-peer-dependencies=false")
    {
        return None;
    }
    Some(())
}

// share.sh's pinned directory/file exports are all literal paths with a
// single, previously defined root. Never evaluate shell code in the panel.
fn paths(cmd: &mut Command) -> Option<()> {
    let text = contents(SHELL[1])?;
    let (header, _) = text.split_once("## 清单文件")?;
    let mut values = BTreeMap::from([("QL_DIR", "/ql".to_owned())]);
    for line in header.lines().filter_map(|s| s.strip_prefix("export ")) {
        let (name, expr) = line.split_once("=$")?;
        let (root, suffix) = expr.split_once('/').unwrap_or((expr, ""));
        let mut value = values.get(root)?.clone();
        if !suffix.is_empty() {
            value.push('/');
            value.push_str(suffix)
        }
        cmd.env(name, &value);
        values.insert(name, value);
    }
    (values.get("dir_scripts")?.as_str() == "/ql/data/scripts").then_some(())
}

// Accept only literal exports and the inert non-exported sample settings.
// Quotes, expansions, continuations and shell-affecting names fall back.
fn config(cmd: &mut Command, text: &str, generated: bool) -> Option<()> {
    for line in text.lines().map(|l| l.trim_matches([' ', '\t'])) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let export = line.strip_prefix("export ");
        let (name, raw) = export.unwrap_or(line).split_once('=')?;
        let value = if let Some(v) = raw.strip_prefix('\'') {
            v.strip_suffix('\'').filter(|s| !s.contains('\''))?
        } else if let Some(v) = raw.strip_prefix('"') {
            v.strip_suffix('"')
                .filter(|s| !s.contains(['"', '$', '\\', '\x60']))?
        } else if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
            raw
        } else {
            return None;
        };
        if export.is_none() {
            if generated
                || env::var_os(name).is_some()
                || !match name {
                    "CommandTimeoutTime" | "RandomDelay" => value.is_empty(),
                    "AutoDelCron"
                    | "AutoAddCron"
                    | "DefaultCronRule"
                    | "RepoFileExtensions"
                    | "ProxyUrl"
                    | "CpuWarn"
                    | "MemoryWarn"
                    | "DiskWarn"
                    | "RandomDelayFileExtensions"
                    | "RandomDelayIgnoredMinutes"
                    | "EnableExtraShell"
                    | "AutoStartBot"
                    | "BotRepoUrl" => true,
                    _ => false,
                }
            {
                return None;
            }
        } else {
            if !name.as_bytes().first()?.is_ascii_uppercase()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                || name.starts_with("QL_")
                || name.starts_with("NPM_")
                || name.starts_with("PNPM_")
                || name.starts_with("BASH")
                || name.starts_with("LD_")
                || env::var_os(name).is_some()
                || matches!(
                    name,
                    "PATH"
                        | "CDPATH"
                        | "SHELLOPTS"
                        | "POSIXLY_CORRECT"
                        | "ENV"
                        | "IFS"
                        | "RANDOM"
                        | "SECONDS"
                        | "UID"
                        | "EUID"
                        | "PPID"
                        | "PWD"
                        | "OLDPWD"
                        | "SHLVL"
                        | "ID"
                        | "MANUAL"
                        | "TZ"
                        | "NODE_OPTIONS"
                        | "NODE_PATH"
                        | "PREV_NODE_PATH"
                        | "XDG_CONFIG_HOME"
                        | "PYTHONUNBUFFERED"
                )
            {
                return None;
            }
            cmd.env(name, value);
        }
    }
    Some(())
}

// For implicit scripts check_file lets the existing language preload
// consume env.js/env.py and run the language-specific hooks. Never source
// env.sh as well, or inject these options into explicit interpreters.
fn preload(cmd: &mut Command, implicit: Option<&str>) -> Option<()> {
    let file = "/ql/shell/preload/env.sh";
    let Some(program) = implicit else {
        return config(cmd, &contents(file)?, true);
    };
    if absent(file) {
        return Some(());
    }
    if !fs::symlink_metadata(file).ok()?.is_file()
        || cmd.get_envs().any(|(key, _)| key == "PYTHONPATH")
    {
        return None;
    }
    let python = env::var_os("PYTHONPATH").unwrap_or_default();
    cmd.env("PREV_NODE_OPTIONS", "")
        .env("PREV_PYTHONPATH", &python);
    if program == "node" {
        cmd.env("NODE_OPTIONS", "-r \"/ql/shell/preload/sitecustomize.js\" ");
    } else {
        let mut paths = std::ffi::OsString::from("/ql/shell/preload:/ql/data/config:");
        paths.push(python);
        cmd.env("PYTHONPATH", paths);
    }
    Some(())
}

pub(super) fn prepare(cmd: &mut Command, implicit: Option<&str>) -> Option<bool> {
    let expected = env::var(STAMP).ok()?;
    stock()?;
    paths(cmd)?;
    config(cmd, &contents("/ql/data/config/config.sh")?, false)?;
    let lang = match contents("/ql/shell/preload/lang_env.sh")?.trim() {
        "" => env::var("QL_LANG").unwrap_or_default(),
        "export QL_LANG='zh'" => {
            cmd.env("QL_LANG", "zh");
            "zh".to_owned()
        }
        "export QL_LANG='en'" => {
            cmd.env("QL_LANG", "en");
            "en".to_owned()
        }
        _ => return None,
    };
    if !matches!(lang.as_str(), "" | "zh" | "en") {
        return None;
    }
    preload(cmd, implicit)?;
    for hook in [
        "/ql/data/config/task_before.sh",
        "/ql/data/config/task_after.sh",
    ] {
        if contents(hook)?.lines().any(|line| {
            let s = line.trim_start_matches([' ', '\t']);
            !s.is_empty() && !s.starts_with('#')
        }) {
            return None;
        }
    }
    if stamp()? != expected {
        return None;
    }
    let level = env::var("SHLVL")
        .unwrap_or_else(|_| "0".to_owned())
        .parse::<u16>()
        .ok()?;
    if level > 995 {
        return None;
    }
    cmd.env_remove(STAMP)
        .env("SHLVL",(level+1).to_string())
        .env("cmd_ql","ql").env("cmd_task","task")
        .env("PYTHONUNBUFFERED","1")
        .env("PREV_NODE_PATH","/usr/local/bin:/usr/local/lib/node_modules")
        .env("QL_NODE_GLOBAL_PATH","/ql/data/dep_cache/node/global/5/node_modules")
        .env("NODE_PATH","/usr/local/bin:/usr/local/lib/node_modules:/ql/data/deps:/ql/data/dep_cache/node/global/5/node_modules");
    Some(lang == "en")
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_exports_are_forwarded() {
        let mut cmd = Command::new("unused");
        assert!(
            config(
                &mut cmd,
                "# generated\nexport QLTEST_NAME='literal $value & text'\n",
                true
            )
            .is_some()
        );
        assert_eq!(
            cmd.get_envs().next().unwrap().1.unwrap(),
            "literal $value & text"
        );
        for text in [
            "CommandTimeoutTime=\"30s\"",
            "RandomDelay=12",
            "cd /tmp",
            "export KEY=$(echo 1)",
            "export A=\"\x60date\x60\"",
            "export KEY='a' && echo 'b'",
            "export PATH='/tmp'",
            "export BASH_ENV='/tmp/user'",
            "export NPM_CONFIG_PREFIX='/tmp'",
            "export QL_LANG='foo'",
            "export AB=\"a\\nb\"",
            "export TEST='a'\necho hi",
        ] {
            assert!(config(&mut cmd, text, false).is_none(), "{text}");
        }
        assert!(config(&mut cmd, "RandomDelay=\"\"", true).is_none());
    }

    #[test]
    fn pinned_wrapper_matches_the_repository() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        // Standalone source archives can omit shell assets.
        if !root.join("shell").is_dir() {
            return;
        }
        let paths: Vec<_> = SHELL
            .iter()
            .map(|s| root.join(s.strip_prefix("/ql/").unwrap()))
            .collect();
        let refs: Vec<_> = paths.iter().map(|p| p.to_str().unwrap()).collect();
        assert!(
            verified(&refs, SHELL_DIGEST).is_some(),
            "review task compatibility before updating the shell digest"
        );
    }
}
