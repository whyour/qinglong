//! One-time import of the old two-archive feed. Only an installation
//! predating format 2 can select it. Never retry a bad bundle as a ZIP.
use super::super::{BACKEND, NATIVE, hex};
use super::{
    Job, Result, Stage, check_payload, digest, lock, native, read_json, repair, runtime, transfer,
    write,
};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::{fs, io};

fn pinned_info(dir: &Path, branch: &str) -> Result<Value> {
    let base = "https://raw.githubusercontent.com/whyour/qinglong-static";
    let read = |name: &str, url: &str| -> Result<Value> {
        let path = dir.join(name);
        transfer::fetch(url, &path, 1 << 20, None)?;
        read_json(&path, 1 << 20)
    };
    let current = read("branch.json", &format!("{base}/{branch}/build-info.json"))?;
    if !hex(&current["sourceCommit"], 40) {
        return Err("invalid branch commit".into());
    }
    let commit = current["sourceCommit"].as_str().unwrap();
    let info = read("info.json", &format!("{base}/upgrade-info/{commit}.json"))?;
    if info["version"] != 1
        || info["sourceCommit"] != commit
        || !hex(&info["staticCommit"], 40)
        || ["qinglong", "qinglong-static"].iter().any(|name| {
            let entry = &info["archives"][name];
            !hex(&entry["sha256"], 64)
                || !entry["size"]
                    .as_u64()
                    .is_some_and(|n| (1..=512 << 20).contains(&n))
        })
    {
        return Err("invalid upgrade metadata".into());
    }
    Ok(info)
}

fn unzip(archive: &Path, dir: &Path, expected: &str) -> Result<()> {
    // A private extraction directory prevents overwriting either archive.
    // Read zipinfo as a bounded stream and reject non-regular members.
    let mut cmd = Process::new("timeout");
    cmd.args(["-k", "2", "120", "unzip", "-Z", "-l"])
        .arg(archive)
        .env_remove("UNZIP")
        .env_remove("UNZIPOPT")
        .env_remove("ZIPINFO")
        .env_remove("ZIPINFOOPT")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    let mut child = cmd.spawn()?;
    let result = (|| -> Result<()> {
        use std::io::BufRead;
        let mut listing = io::BufReader::new(child.stdout.take().ok_or("missing zip listing")?);
        let mut count = 0;
        let mut total = 0u64;
        let mut line = String::new();
        loop {
            line.clear();
            if (&mut listing).take(8193).read_line(&mut line)? == 0 {
                break;
            }
            if line.len() > 8192 {
                return Err("oversized zip entry".into());
            }
            if line.starts_with("Archive:")
                || line.starts_with("Zip file size:")
                || line.contains(" bytes uncompressed,")
                    && line
                        .split_whitespace()
                        .next()
                        .is_some_and(|n| n.parse::<u32>().is_ok())
            {
                continue;
            }
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields.len() < 10 || !matches!(line.as_bytes().first(), Some(b'-' | b'd' | b'?')) {
                return Err("invalid source zip member type".into());
            }
            count += 1;
            let size = fields[3].parse::<u64>()?;
            total = total.checked_add(size).ok_or("zip entry overflow")?;
            if count > 200000 || total > 2u64 << 30 {
                return Err("source zip exceeds limits".into());
            }
            let name = fields[9];
            if name.split('/').next() != Some(expected)
                || line.contains('\\')
                || line.split('/').any(|s| s == ".." || s.trim_end() == "..")
            {
                return Err("unsafe source zip member".into());
            }
        }
        if count == 0 {
            return Err("empty source zip".into());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    if !status.success() {
        return Err("source archive listing failed".into());
    }
    let status = Process::new("timeout")
        .args(["-k", "2", "300", "unzip", "-nq"])
        .arg(archive)
        .arg("-d")
        .arg(dir)
        .env_remove("UNZIP")
        .env_remove("UNZIPOPT")
        .stdin(Stdio::null())
        .status()?;
    if !status.success() {
        return Err("source extraction failed".into());
    }
    lock::directory(&dir.join(expected))
}

fn archive(
    job: &mut Job,
    dir: &Path,
    repo: &str,
    reference: &str,
    branch: &str,
    info: &Value,
) -> Result<PathBuf> {
    let file = dir.join(format!("{repo}.zip"));
    let entry = &info["archives"][repo];
    let limit = entry["size"].as_u64().unwrap_or(512 << 20);
    job.publish(json!({"artifact":repo,"phase":"downloading","downloadedBytes":0,"totalBytes":entry["size"],"percent":null}))?;
    let url = format!("https://codeload.github.com/whyour/{repo}/zip/{reference}");
    let expected = !info.is_null();
    let hash = match transfer::fetch(&url, &file, limit, expected.then_some(job)) {
        Ok(hash) => hash,
        Err(_) => {
            if file.try_exists()? {
                fs::remove_file(&file)?;
            }
            let url = format!("https://gitee.com/whyour/{repo}/repository/archive/{reference}.zip");
            transfer::fetch(&url, &file, limit, expected.then_some(job))?
        }
    };
    if expected && (hash != entry["sha256"] || file.metadata()?.len() != limit) {
        return Err("source archive checksum mismatch".into());
    }
    job.phase("extracting")?;
    let work = tempfile::tempdir_in(dir)?;
    let name = format!("{repo}-{reference}");
    unzip(&file, work.path(), &name)?;
    let dest = dir.join(format!("{repo}-{branch}"));
    fs::rename(work.path().join(name), &dest)?;
    fs::remove_file(file)?;
    Ok(dest)
}

pub(super) fn stage_source(job: &mut Job, dir: &Path, branch: &str, name: &str) -> Result<Value> {
    let info = pinned_info(dir, branch).unwrap_or(Value::Null);
    let assets = archive(
        job,
        dir,
        "qinglong-static",
        info["staticCommit"].as_str().unwrap_or(branch),
        branch,
        &info,
    )?;
    let build: Value = read_json(&assets.join("build-info.json"), 4 << 20)?;
    if !hex(&build["sourceCommit"], 40)
        || !hex(&build["files"][NATIVE], 64)
        || (!info.is_null() && info["sourceCommit"] != build["sourceCommit"])
    {
        return Err("invalid source release".into());
    }
    let source = archive(
        job,
        dir,
        "qinglong",
        build["sourceCommit"].as_str().unwrap(),
        branch,
        &info,
    )?;
    job.phase("verifying")?;
    if source.join("node_modules").try_exists()?
        || digest(&source.join("pnpm-lock.yaml"))? != build["lockfileSha256"]
    {
        return Err("invalid source dependencies".into());
    }
    let changed = !job.root.join("node_modules").is_dir()
        || ["package.json", "pnpm-lock.yaml"].iter().any(|p| {
            digest(&job.root.join(p))
                .ok()
                .zip(digest(&source.join(p)).ok())
                .is_none_or(|(a, b)| a != b)
        });
    if changed {
        fs::create_dir(source.join("node_modules"))?;
    }
    write(
        &dir.join("ready.json"),
        &json!({"source":source,"static":assets,"root":job.root,
        "sourceCommit":build["sourceCommit"],"dependenciesChanged":changed}),
    )?;
    let selected = Stage::open(&job.root, branch, name)?;
    check_payload(&selected, &source, &assets, None)?;
    if changed {
        job.phase("dependencies")?;
        repair::install(&source, &runtime()?)?;
        check_payload(&selected, &source, &assets, None)?;
    }
    if build.get("rustUpgrade").is_some() {
        job.phase("prestarting")?;
        native::prestart(&selected)?;
    }
    Ok(
        json!({"phase":"ready","status":"ready","stageDirectory":name,"version":selected.meta["version"],
        "sourceCommit":build["sourceCommit"],"backendSha256":build["files"][BACKEND],
        "nativeSha256":build["files"][NATIVE]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_zip_only_accepts_a_single_tree_of_regular_files() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("sample.zip");
        for (entry, mode, ok) in [
            ("qinglong-abc/a b", 0o100644, true),
            ("other/name", 0o100644, false),
            ("qinglong-abc/../outside", 0o100644, false),
            ("qinglong-abc/link", 0o120777, false),
        ] {
            let status = Process::new("python3")
                .args([
                    "-I",
                    "-c",
                    r#"import sys,zipfile
with zipfile.ZipFile(sys.argv[1],'w') as archive:
    item=zipfile.ZipInfo(sys.argv[2])
    item.external_attr=int(sys.argv[3])<<16
    archive.writestr(item,'data')"#,
                ])
                .arg(&file)
                .arg(entry)
                .arg(mode.to_string())
                .status()
                .unwrap();
            assert!(status.success());
            let dest = tempfile::tempdir_in(tmp.path()).unwrap();
            assert_eq!(
                unzip(&file, dest.path(), "qinglong-abc").is_ok(),
                ok,
                "{entry}"
            );
        }
    }
}
