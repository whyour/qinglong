//! Repair a staged dependency tree only, using the installed frozen pnpm.
//! pnpm may itself require Node; it is never run during a native upgrade.
use super::{Result, digest, lock, read_json, write};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::{env, fs};

fn installed_headers(node: &Path, version: &str) -> Option<PathBuf> {
    let home = node.parent()?.parent()?;
    let header = fs::read_to_string(home.join("include/node/node_version.h")).ok()?;
    let mut numbers = Vec::new();
    for token in ["MAJOR", "MINOR", "PATCH"] {
        let expected = format!("NODE_{token}_VERSION");
        let value = header.lines().find_map(|line| {
            let mut words = line.split_whitespace();
            if words.next()? == "#define" && words.next()? == expected {
                words.next()
            } else {
                None
            }
        })?;
        numbers.push(value);
    }
    (numbers.join(".") == version.trim_start_matches('v')).then(|| home.to_owned())
}

pub(super) fn install(source: &Path, runtime: &Value) -> Result<()> {
    let work = tempfile::Builder::new()
        .prefix("repair-")
        .tempdir_in(source.parent().ok_or("missing staging directory")?)?;
    let dest = work.path();
    let mut pkg: Value = read_json(&source.join("package.json"), 4 << 20)?;
    if pkg["packageManager"] != "pnpm@8.3.1" {
        return Err("unsupported frozen package manager".into());
    }
    pkg["scripts"] = json!({});
    write(&dest.join("package.json"), &pkg)?;
    let lockfile = source.join("pnpm-lock.yaml");
    let original = digest(&lockfile)?;
    fs::copy(&lockfile, dest.join("pnpm-lock.yaml"))?;
    let small = runtime["target"]["arch"] == "armv6";
    let run = |args: &[&str], version: bool| -> Result<()> {
        let mut cmd = Process::new("timeout");
        cmd.args(["-k", "2", if small { "1800" } else { "600" }, "pnpm"])
            .args(args)
            .current_dir(dest)
            .env_clear()
            .env("HOME", dest)
            .env("TMPDIR", dest)
            .env("PATH", env::var_os("PATH").ok_or("missing PATH")?)
            .env(
                "NODE_OPTIONS",
                if small {
                    "--jitless --max-old-space-size=256"
                } else {
                    "--max-old-space-size=384"
                },
            )
            .env("NODE_PATH", "")
            .env("CI", "true")
            .env("npm_config_jobs", "1")
            .env("MAKEFLAGS", "-j1")
            .stdin(Stdio::null());
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "no_proxy",
        ] {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        if small {
            cmd.env("npm_config_build_from_source", "true")
                .env("npm_config_force_process_config", "true");
            for key in ["CFLAGS", "CXXFLAGS"] {
                cmd.env(key, "-march=armv6 -mfpu=vfp -mfloat-abi=hard");
            }
        }
        if let Some(root) = installed_headers(
            Path::new(runtime["execPath"].as_str().ok_or("missing node path")?),
            runtime["node"].as_str().ok_or("missing node version")?,
        ) {
            cmd.env("npm_config_nodedir", root)
                .env("npm_config_force_process_config", "true");
        }
        if version {
            let output = cmd.output()?;
            if !output.status.success() || std::str::from_utf8(&output.stdout)?.trim() != "8.3.1" {
                return Err("dependency repair requires installed pnpm 8.3.1".into());
            }
        } else if !cmd.stdout(Stdio::null()).status()?.success() {
            return Err("frozen dependency repair failed".into());
        }
        Ok(())
    };
    run(&["--version"], true)?;
    run(
        &[
            "install",
            "--prod",
            "--frozen-lockfile",
            "--ignore-scripts",
            "--child-concurrency=1",
            "--network-concurrency=2",
        ],
        false,
    )?;
    run(&["rebuild", "sqlite3", "@whyour/sqlite3"], false)?;
    if digest(&dest.join("pnpm-lock.yaml"))? != original || digest(&lockfile)? != original {
        return Err("dependency repair changed the frozen lockfile".into());
    }
    lock::directory(&dest.join("node_modules"))?;
    let modules = source.join("node_modules");
    if modules.try_exists()? {
        lock::directory(&modules)?;
        fs::rename(&modules, dest.join("old-modules"))?;
    }
    fs::rename(dest.join("node_modules"), modules)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn headers_must_match_all_version_fields() {
        let work = tempfile::tempdir().unwrap();
        let inc = work.path().join("include/node");
        fs::create_dir_all(&inc).unwrap();
        fs::write(inc.join("node_version.h"),"#define NODE_MAJOR_VERSION 20\n#define NODE_MINOR_VERSION 18\n#define NODE_PATCH_VERSION 1\n").unwrap();
        let node = work.path().join("bin/node");
        assert!(installed_headers(&node, "v20.18.1").is_some());
        assert!(installed_headers(&node, "v20.18.0").is_none());
    }

    #[test]
    fn unsupported_manager_preserves_original_files() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path().join("source");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("package.json"), r#"{"packageManager":"pnpm@9"}"#).unwrap();
        assert!(install(&root, &json!({})).is_err());
        assert_eq!(fs::read_dir(work.path()).unwrap().count(), 1);
    }
}
