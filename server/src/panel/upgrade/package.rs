//! Native installation in a private slot. All filesystem work runs on a
//! blocking thread, off the single-threaded panel and scheduler executor.
use super::{BIN, JOB, Result, SLOTS, base, digest, lock, slot, write};
use crate::panel::account::uuid;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::{env, fs, io};
use std::{
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
mod bundle;
mod inventory;
use inventory::{Entry, Inventory};
pub(crate) mod download;
mod unpack;
const NATIVE: &str = "build/qinglong-runtime-shadow";
const BACKEND: &str = "build/app.js";

// Old staged jobs bind backendSha256 to app.js and nativeSha256 to the ELF.
// A standalone bundle has one entry, so both digests must identify the ELF.
fn backend_digest(build: &Value) -> &Value {
    &build["files"][if build["panel"] == "rust" {
        NATIVE
    } else {
        BACKEND
    }]
}

#[test]
fn standalone_job_binds_the_executable() {
    let mut build = json!({"files":{(BACKEND):"old",(NATIVE):"elf"}});
    assert_eq!(backend_digest(&build), "old");
    build["panel"] = json!("rust");
    assert_eq!(backend_digest(&build), "elf");
    build["files"].as_object_mut().unwrap().remove(NATIVE);
    assert!(backend_digest(&build).is_null());
}

fn regular(path: &Path) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err("expected regular release file".into());
    }
    Ok(file)
}

fn bytes(path: &Path, max: u64) -> Result<Vec<u8>> {
    let file = regular(path)?;
    let mut raw = Vec::new();
    file.take(max + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > max {
        return Err("oversize release metadata".into());
    }
    Ok(raw)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path, max: u64) -> Result<T> {
    Ok(serde_json::from_slice(&bytes(path, max)?)?)
}
fn hex(v: &Value, n: usize) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == n
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}
pub(crate) fn version(source: &Path) -> Result<String> {
    let raw = String::from_utf8(bytes(&source.join("version.yaml"), 1 << 20)?)?;
    let v = raw
        .trim_start_matches('\u{feff}')
        .lines()
        .find_map(|line| line.strip_prefix("version:"))
        .map(str::trim)
        .map(|v| v.trim_matches(['\'', '"']))
        .ok_or("missing release version")?;
    semver::Version::parse(v).map_err(|_| "invalid release version")?;
    Ok(v.to_owned())
}

// Recheck the installed version whenever a stage is opened, including
// offline files, custom indexes and a previously downloaded ready pointer.
fn validate_target(current: &str, incoming: &str) -> Result<()> {
    let installed = semver::Version::parse(current)?;
    let target = semver::Version::parse(incoming)?;
    if target.cmp_precedence(&installed).is_lt() {
        return Err("远程版本低于当前版本，已停止更新".into());
    }
    Ok(())
}

#[test]
fn stage_rechecks_release_order() {
    assert!(validate_target("3.0.0", "2.25.0").is_err());
    assert!(validate_target("3.0.0", "3.0.0-rc.1").is_err());
    assert!(validate_target("3.0.0+one", "3.0.0+two").is_ok());
    assert!(validate_target("3.0.0-rc.10", "3.0.0").is_ok());
    assert!(validate_target("2.25.0", "3.0.0").is_ok());
}

pub(crate) fn release_branch() -> &'static str {
    match env::var("QL_BRANCH").as_deref() {
        Ok("develop" | "debian-dev") => "develop",
        Ok("rust") => "rust",
        Ok("rc" | "debian-rc") => "rc",
        _ => "master",
    }
}

struct Stage {
    dir: PathBuf,
    source: PathBuf,
    assets: PathBuf,
    ready: Value,
    build: Value,
    meta: Value,
}
impl Stage {
    fn select(root: &Path) -> Result<Self> {
        let tmp = root.join(".tmp");
        let branch = release_branch();
        let pointer: Value = read_json(&tmp.join(format!("upgrade-ready-{branch}.json")), 4096)?;
        let name = pointer["directory"]
            .as_str()
            .filter(|s| {
                s.starts_with("upgrade-")
                    && s.len() > 8
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            })
            .ok_or("invalid staged pointer")?;
        Self::open(root, branch, name)
    }
    fn open(root: &Path, branch: &str, name: &str) -> Result<Self> {
        let dir = root.join(".tmp").join(name);
        let source = dir.join(format!("qinglong-{branch}"));
        let assets = dir.join(format!("qinglong-static-{branch}"));
        for p in [&dir, &source, &assets] {
            lock::directory(p)?;
        }
        let ready: Value = read_json(&dir.join("ready.json"), 65536)?;
        let build: Value = read_json(&assets.join("build-info.json"), 4 << 20)?;
        let files = &build["files"];
        if ready["source"] != json!(source)
            || ready["static"] != json!(assets)
            || (!ready["root"].is_null() && ready["root"] != json!(root))
            || ready["sourceCommit"] != build["sourceCommit"]
            || !ready["dependenciesChanged"].is_boolean()
            || build["version"] != 1
            || build["dirty"] != false
            || !hex(&build["sourceCommit"], 40)
            || !hex(&build["lockfileSha256"], 64)
            || !hex(backend_digest(&build), 64)
            || (build["panel"] == "rust"
                && (ready["bundle"] != true
                    || build["rustUpgrade"]["format"] != 1
                    || files.get(BACKEND).is_some()))
            || [NATIVE, "dist/index.html"]
                .iter()
                .any(|name| !hex(&files[*name], 64))
            || env::var("QL_RUST_RELEASE_SHA256").is_ok_and(|v| !v.is_empty() && v != files[NATIVE])
        {
            return Err("invalid native release metadata".into());
        }
        if ready["dependenciesChanged"] == true {
            lock::directory(&source.join("node_modules"))?;
        } else {
            if ready["bundle"] == true
                || !root.join("node_modules").is_dir()
                || source.join("node_modules").try_exists()?
            {
                return Err("invalid shared dependencies".into());
            }
            for name in ["package.json", "pnpm-lock.yaml"] {
                regular(&source.join(name))?;
                if digest(&source.join(name))? != digest(&root.join(name))? {
                    return Err("installed dependencies changed".into());
                }
            }
        }
        let incoming = version(&source)?;
        validate_target(&version(root)?, &incoming)?;
        let manifest: Value = read_json(&source.join("package.json"), 4 << 20)?;
        if manifest["version"].as_str() != Some(incoming.as_str()) {
            return Err("package and release versions differ".into());
        }
        let meta = json!({"version":incoming,"sourceCommit":build["sourceCommit"],
                        "backendSha256":files[NATIVE],"stageDirectory":name});
        Ok(Self {
            dir,
            source,
            assets,
            ready,
            build,
            meta,
        })
    }
}

// Match the Node apply path while both upgrade locks are held. Refusing
// a conflicting or live job must never replace its state.
fn select_for_apply(root: &Path, mut current: Value) -> Result<Stage> {
    let selected = (|| -> Result<Stage> {
        let stage = Stage::select(root)?;
        if !stage.ready["upgradeTarget"].is_null()
            && (current["status"] != "ready"
                || stage.ready["downloadId"] != current["id"]
                || stage.ready["upgradeTarget"] != current["upgradeTarget"])
        {
            return Err("expired release confirmation".into());
        }
        if current["status"] == "ready"
            && (["sourceCommit", "version", "stageDirectory"]
                .iter()
                .any(|k| current[*k] != stage.meta[*k])
                // Node and older Rust stagers only bound the JS entry here.
                || &current["backendSha256"] != backend_digest(&stage.build)
                || current.get("nativeSha256").is_some_and(|sha|sha!=&stage.meta["backendSha256"]))
        {
            return Err("prepared package changed".into());
        }
        Ok(stage)
    })();
    if let Err(error) = &selected {
        let fields = current.as_object_mut().ok_or("invalid upgrade status")?;
        fields.remove("log");
        fields.insert("status".into(), json!("failed"));
        fields.insert("phase".into(), json!("verifying"));
        fields.insert("error".into(), json!(error.to_string()));
        write(&root.join(JOB), &current)?;
    }
    selected
}

#[test]
fn missing_ready_pointer_records_failure_without_copying_log() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join(".tmp")).unwrap();
    let old = json!({"status":"ready","id":"prior","log":"transient"});
    assert!(select_for_apply(root.path(), old).is_err());
    let state: Value = read_json(&root.path().join(JOB), 4096).unwrap();
    assert_eq!(state["status"], "failed");
    assert_eq!(state["phase"], "verifying");
    assert_eq!(state["id"], "prior");
    assert!(!state["error"].as_str().unwrap().is_empty());
    assert!(state.get("log").is_none());
}

pub(super) fn admit(root: &Path, data: &Path, download_id: Value) -> Result<Value> {
    let tmp = root.join(".tmp");
    let _locks = lock::acquire_both(&tmp)?;
    let current = crate::panel::upgrade::status::status(&tmp)?;
    if matches!(
        current["status"].as_str(),
        Some("running" | "starting" | "restarting")
    ) {
        if current["action"] != "apply" || current["downloadId"] != download_id {
            return Err("conflicting upgrade".into());
        }
        return Ok(json!({"job":current,"created":false}));
    }
    if root == data || !data.is_absolute() || !root.is_absolute() || !base()?.is_absolute() {
        return Err("separate installation and data roots required".into());
    }
    if (!download_id.is_null() || !current["upgradeTarget"].is_null())
        && (current["action"] != "download"
            || current["status"] != "ready"
            || current["id"] != download_id
            || download_id.is_null())
    {
        return Err("download confirmation expired".into());
    }
    let stage = select_for_apply(root, current)?;
    let mut job = stage.meta;
    job["downloadId"] = download_id;
    job.as_object_mut().unwrap().extend(json!({
        "id":uuid().ok_or("missing job token")?, "action":"apply","status":"running","phase":"verifying",
        "pid":std::process::id(),"startedAt":SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64,"rust":true
    }).as_object().unwrap().clone());
    let mut log = tempfile::NamedTempFile::new_in(&tmp)?;
    log.write_all(b"Verifying native panel release\n")?;
    log.persist(tmp.join("panel-upgrade.log"))?;
    write(&root.join(JOB), &job)?;
    Ok(json!({"job":job,"created":true}))
}

struct CopyCheck {
    budget: Option<unpack::ExtractionBudget>,
    inventory: Option<Inventory>,
    assets: serde_json::Map<String, Value>,
    start: Instant,
}

impl CopyCheck {
    fn copy_tree(&mut self, from: &Path, to: &Path, prefix: &str, depth: usize) -> Result<()> {
        if depth > 128 {
            return Err("release directory too deep".into());
        }
        for entry in fs::read_dir(from)? {
            if self.start.elapsed() > Duration::from_secs(300) {
                return Err("installation timed out".into());
            }
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "invalid filename")?;
            if prefix == "source"
                && matches!(
                    name.as_str(),
                    "data" | ".tmp" | ".git" | ".env" | "static" | ".rust-releases"
                )
            {
                return Err("reserved release path".into());
            }
            let key = format!("{prefix}/{name}");
            let src = entry.path();
            let dest = to.join(&name);
            let kind = entry.file_type()?;
            // Keep the existing hard install deadline even at 200k files.
            if self.budget.is_some() && self.start.elapsed() >= Duration::from_secs(90) {
                self.budget = None;
            }
            if let Some(budget) = &mut self.budget {
                budget.account(0, true);
            }
            if kind.is_dir() {
                if src != dest {
                    fs::create_dir(&dest)?;
                }
                self.copy_tree(&src, &dest, &key, depth + 1)?;
                continue;
            }
            let expected = self
                .inventory
                .as_mut()
                .map(|files| files.remove(&key))
                .transpose()?;
            let asset = key.strip_prefix("static/");
            if kind.is_symlink() && asset.is_none() {
                let link = fs::read_link(&src)?;
                let boundary = src
                    .ancestors()
                    .nth(depth + 1)
                    .ok_or("missing release root")?;
                if link.is_absolute() || !src.canonicalize()?.starts_with(boundary)
                    || expected.is_some_and(|e|!matches!(e,Entry::Link{link:target} if Path::new(&target).as_os_str()==link.as_os_str())){
                    return Err("invalid bundle link".into());
                }
                // Reject lexical traversal too, including a link that leaves the
                // tree and comes back via another symlink outside the payload.
                let mut level = depth;
                for part in link.components() {
                    match part {
                        std::path::Component::Normal(_) => level += 1,
                        std::path::Component::CurDir => {}
                        std::path::Component::ParentDir if level > 0 => level -= 1,
                        _ => return Err("bundle link escapes payload".into()),
                    }
                }
                if src != dest {
                    symlink(link, dest)?;
                }
                continue;
            }
            if !kind.is_file() {
                return Err("unsupported bundle entry".into());
            }
            let mut input = regular(&src)?;
            let mode = input.metadata()?.permissions().mode() & 0o777;
            if src != dest {
                let mut output = fs::File::create_new(&dest)?;
                unpack::copy_limited(&mut input, &mut output, &mut self.budget)?;
                output.set_permissions(fs::Permissions::from_mode(mode))?;
            }
            let hash = digest(&dest)?;
            if expected
                .is_some_and(|e| !matches!(e,Entry::File{mode:m,sha256} if m==mode && sha256==hash))
            {
                return Err("bundle checksum or file mode mismatch".into());
            }
            if let Some(relative) = asset
                && relative != "build-info.json"
                && self.assets.remove(relative) != Some(Value::String(hash))
            {
                return Err("static file checksum mismatch".into());
            }
        }
        Ok(())
    }
}

fn check_payload(
    stage: &Stage,
    dest: &Path,
    assets: &Path,
    inventory: Option<Inventory>,
) -> Result<()> {
    let mut check = CopyCheck {
        budget: if stage.source == dest {
            None
        } else {
            unpack::ExtractionBudget::new()
        },
        start: Instant::now(),
        inventory,
        assets: stage.build["files"]
            .as_object()
            .ok_or("invalid static inventory")?
            .clone(),
    };
    check.copy_tree(&stage.source, dest, "source", 0)?;
    if assets != stage.assets {
        fs::create_dir(assets)?;
    }
    check.copy_tree(&stage.assets, assets, "static", 0)?;
    if !check.assets.is_empty()
        || !check
            .inventory
            .as_ref()
            .map(Inventory::empty)
            .transpose()?
            .unwrap_or(true)
        || read_json::<Value>(&assets.join("build-info.json"), 4 << 20)? != stage.build
        || digest(&dest.join("pnpm-lock.yaml"))? != stage.build["lockfileSha256"]
        || version(dest)? != stage.meta["version"]
    {
        return Err("incomplete or changed release".into());
    }
    for name in [
        "package.json",
        "pnpm-lock.yaml",
        "sample/config.sample.sh",
        "shell/cron-command.py",
        "shell/task.sh",
        "shell/otask.sh",
    ] {
        regular(&dest.join(name))?;
    }
    if stage.build["panel"] == "rust" {
        for name in [
            "shell/preload/script-api.cjs",
            "node_modules/nodemailer/package.json",
            "node_modules/undici/package.json",
            "node_modules/ip2region/data/ip2region.db",
            "node_modules/ip2region/data/ipv6wry.db",
        ] {
            regular(&dest.join(name))?;
        }
    } else {
        for name in [
            "back/shared/managedExit.cjs",
            "cli/src/internal/maintenance/panelUpgrade.cjs",
            "cli/src/internal/maintenance/upgradeArtifacts.cjs",
        ] {
            regular(&dest.join(name))?;
        }
        if stage.ready["bundle"] == true {
            regular(&dest.join("node_modules/sqlite3/package.json"))?;
        }
    }
    Ok(())
}

fn install(stage: Stage, root: &Path, data: &Path, dest: &Path) -> Result<()> {
    check_payload(
        &stage,
        dest,
        &dest.join("static"),
        bundle::inventory(&stage)?,
    )?;
    let modules = dest.join("node_modules");
    if stage.ready["dependenciesChanged"] == false {
        for name in ["package.json", "pnpm-lock.yaml"] {
            if digest(&root.join(name))? != digest(&dest.join(name))? {
                return Err("installed dependencies changed".into());
            }
        }
        symlink(root.join("node_modules").canonicalize()?, modules)?;
    } else {
        lock::directory(&modules)?;
    }
    symlink(data, dest.join("data"))?;
    lock::ensure(&dest.join(".tmp"))?;
    if root.join(".env").try_exists()? {
        let mut input = regular(&root.join(".env"))?;
        let mut output = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(dest.join(".env"))?;
        io::copy(&mut input, &mut output)?;
    }
    fs::set_permissions(dest.join(BIN), fs::Permissions::from_mode(0o755))?;
    Ok(())
}

pub(super) fn prepare(root: &Path, data: &Path, job: &Value) -> Result<()> {
    let tmp = root.join(".tmp");
    let _locks = lock::acquire_both(&tmp)?;
    if read_json::<Value>(&root.join(JOB), 65536)? != *job
        || job["rust"] != true
        || job["status"] != "running"
        || job["pid"] != std::process::id()
    {
        return Err("native job lost ownership".into());
    }
    let stage = Stage::select(root)?;
    if stage
        .meta
        .as_object()
        .unwrap()
        .iter()
        .any(|(k, v)| job[k] != *v)
    {
        return Err("prepared package changed".into());
    }
    let home = base()?;
    let slots = home.join(SLOTS);
    lock::ensure(&slots)?;
    let target = slot(&home, job)?;
    let temp = target.with_extension("partial");
    fs::DirBuilder::new().mode(0o700).create(&temp)?;
    let result = install(stage, root, data, &temp).and_then(|_| {
        if read_json::<Value>(&root.join(JOB), 65536)? != *job {
            return Err("native job lost ownership".into());
        }
        fs::rename(&temp, &target)?;
        fs::File::open(slots)?.sync_all()?;
        Ok(())
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&temp);
    }
    result
}

pub(super) fn recover(home: &Path, root: &Path) {
    let tmp = root.join(".tmp");
    lock::recover(&tmp);
    if lock::directory(&tmp).is_ok()
        && lock::directory(&home.join(SLOTS)).is_ok()
        && let Ok(job) = read_json::<Value>(&root.join(JOB), 65536)
        && job["rust"] == true
        && job["status"] == "running"
        && let Ok(target) = slot(home, &job)
    {
        let _ = fs::remove_dir_all(target.with_extension("partial"));
    }
}
