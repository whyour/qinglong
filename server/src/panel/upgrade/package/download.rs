//! One supervised worker per download. The HTTP process keeps serving during
//! network I/O, archive verification and the optional Node compatibility probes.
use super::{
    Entry, Inventory, JOB, NATIVE, Result, Stage, bundle, check_payload, digest, lock, read_json,
    unpack, write,
};
use crate::panel::account::uuid;
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs, io};

mod legacy;
pub(super) mod native;
mod repair;
mod transfer;
pub(crate) use native::self_test;

struct Job {
    root: PathBuf,
    state: Value,
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64)
}

impl Job {
    fn publish(&mut self, patch: Value) -> Result<()> {
        for (k, v) in patch.as_object().ok_or("invalid update patch")? {
            self.state[k] = v.clone();
        }
        self.state["updatedAt"] = json!(now()?);
        write(&self.root.join(JOB), &self.state)
    }
    fn phase(&mut self, name: &str) -> Result<()> {
        self.publish(json!({"phase":name,"percent":null}))
    }
    fn progress(&mut self, done: u64, total: u64) -> Result<()> {
        self.publish(json!({"downloadedBytes":done,"totalBytes":total,"percent":done*100/total}))
    }
}

fn package_key() -> Result<String> {
    let arch = match env::consts::ARCH {
        "x86_64" => "x64",
        "x86" => "ia32",
        "aarch64" => "arm64",
        "powerpc64" if cfg!(target_endian = "little") => "ppc64",
        "s390x" => "s390x",
        "arm" if env!("QL_RUST_TARGET").starts_with("armv7-") => "armv7",
        "arm" if env!("QL_RUST_TARGET").starts_with("arm-") => "armv6",
        _ => return Err("unsupported native platform".into()),
    };
    let libc = if cfg!(target_env = "musl") {
        "musl"
    } else if cfg!(target_env = "gnu") {
        "glibc"
    } else {
        return Err("unknown libc".into());
    };
    Ok(format!("linux-{arch}-{libc}"))
}

pub(crate) fn preview_check() -> Option<Value> {
    transfer::preview_check(&package_key().ok()?).ok()
}

pub(crate) fn official_available(version: &str) -> Option<Value> {
    if ["QL_UPGRADE_INDEX_URL", "QL_UPGRADE_FILE"]
        .iter()
        .any(|name| env::var_os(name).is_some_and(|v| !v.is_empty()))
    {
        return None;
    }
    let branch = super::release_branch();
    transfer::official_available(branch, &package_key().ok()?, version).ok()
}

fn probe_command(action: &str) -> Process {
    let mut cmd = Process::new("node");
    if env!("QL_RUST_TARGET").starts_with("arm-") {
        cmd.arg("--jitless");
    }
    cmd.args(["-e", include_str!("release_probe.cjs"), action])
        .stdin(Stdio::null());
    cmd
}

pub(super) fn runtime() -> Result<Value> {
    let out = probe_command("runtime").output()?;
    if !out.status.success() {
        return Err("cannot inspect installed Node ABI".into());
    }
    let mut runtime: Value = serde_json::from_slice(&out.stdout)?;
    let target = &runtime["target"];
    let key = ["platform", "arch", "libc"]
        .map(|k| target[k].as_str().unwrap_or(""))
        .join("-");
    if key != package_key()?
        || target["endianness"]
            != if cfg!(target_endian = "little") {
                "LE"
            } else {
                "BE"
            }
    {
        return Err("native and Node runtime platforms differ".into());
    }
    let node = Path::new(runtime["execPath"].as_str().ok_or("missing Node path")?);
    runtime["sha256"] = json!(digest(node)?);
    Ok(runtime)
}

pub(super) fn probe(stage: &Stage, action: &str) -> Result<bool> {
    let status = probe_command(action)
        .arg(&stage.source)
        .arg(&stage.assets)
        .stdout(Stdio::inherit())
        .status()?;
    if status.success() {
        return Ok(true);
    }
    if status.code() == Some(42) {
        return Ok(false);
    }
    Err(format!("upgrade {action} probe failed; see upgrade log").into())
}

fn dependencies(dir: &Path, prefix: &str, files: &Inventory, depth: usize) -> Result<()> {
    if depth > 128 {
        return Err("dependency tree too deep".into());
    }
    for child in fs::read_dir(dir)? {
        let child = child?;
        let name = child
            .file_name()
            .into_string()
            .map_err(|_| "invalid dependency name")?;
        let key = format!("{prefix}/{name}");
        let path = child.path();
        let kind = child.file_type()?;
        if kind.is_dir() {
            dependencies(&path, &key, files, depth + 1)?;
        } else if kind.is_file() {
            files.add(
                &key,
                Entry::File {
                    mode: path.symlink_metadata()?.permissions().mode() & 0o777,
                    sha256: digest(&path)?,
                },
            )?;
        } else if kind.is_symlink() {
            files.add(
                &key,
                Entry::Link {
                    link: fs::read_link(path)?
                        .into_os_string()
                        .into_string()
                        .map_err(|_| "invalid dependency link")?,
                },
            )?;
        } else {
            return Err("invalid dependency file".into());
        }
    }
    Ok(())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Stamp<'a> {
    format: u8,
    source_commit: &'a Value,
    manifest_sha256: String,
    node: &'a Value,
    exec_path: &'a Value,
    completed_at: u64,
    native_runtime: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    dependency_files: Option<Inventory>,
}

fn verify(stage: &Stage, runtime: &Value, repair: Option<&Inventory>) -> Result<String> {
    let (files, hash) = bundle::verify_download(stage, runtime, repair)?;
    check_payload(stage, &stage.source, &stage.assets, Some(files))?;
    Ok(hash)
}

fn stage(job: &mut Job, dir: &Path, branch: &str, name: &str) -> Result<Value> {
    let expected = transfer::download(dir, branch, &package_key()?, job)?;
    job.phase("extracting")?;
    let archive = dir.join("bundle.tar.gz");
    unpack::extract(&archive, dir)?;
    fs::remove_file(archive)?;
    let incoming = dir.join("qinglong");
    let source = dir.join(format!("qinglong-{branch}"));
    let assets = dir.join(format!("qinglong-static-{branch}"));
    fs::rename(incoming.join("source"), &source)?;
    fs::rename(incoming.join("static"), &assets)?;
    fs::rename(incoming.join("bundle.json"), dir.join("bundle.json"))?;
    fs::remove_dir(incoming)?;
    job.phase("verifying")?;
    let build: Value = read_json(&assets.join("build-info.json"), 4 << 20)?;
    if let Some(expected) = expected {
        expected.verify(&build)?;
    }
    let mut ready = json!({"root":job.root,"source":source,"static":assets,"bundle":true,"dependenciesChanged":true,
        "sourceCommit":build["sourceCommit"],"downloadId":job.state["id"],"upgradeTarget":job.state["upgradeTarget"]});
    // This directory is private until the final atomic pointer publication.
    write(&dir.join("ready.json"), &ready)?;
    let selected = Stage::open(&job.root, branch, name)?;
    if let Some(version) = job.state.get("expectedVersion")
        && *version != selected.meta["version"]
    {
        return Err("update index and bundle version differ".into());
    }
    let fast = native::runtime(&selected)?;
    let is_native = fast.is_some();
    let runtime = match fast {
        Some(verified) => verified,
        None => runtime()?,
    };
    let hash = verify(&selected, &runtime, None)?;
    let mut repair = None;
    loop {
        job.phase("dependencies")?;
        if is_native {
            job.phase("prestarting")?;
            native::prestart(&selected)?;
            break;
        }
        if probe(&selected, "dependencies")? {
            job.phase("prestarting")?;
            if probe(&selected, "prestarting")? {
                if selected.build.get("rustUpgrade").is_some() {
                    native::prestart(&selected)?;
                }
                break;
            }
        }
        if repair.is_some() {
            return Err("dependency check failed after repair".into());
        }
        if env::var_os("QL_UPGRADE_FILE").is_some_and(|s| !s.is_empty())
            && env::var("QL_UPGRADE_REPAIR_DEPS").as_deref() != Ok("1")
        {
            return Err("Offline dependency check failed; no network access attempted. Use --repair-deps to allow one repair.".into());
        }
        job.phase("repairing")?;
        repair::install(&source, &runtime)?;
        let files = Inventory::new()?;
        lock::directory(&source.join("node_modules"))?;
        dependencies(
            &source.join("node_modules"),
            "source/node_modules",
            &files,
            0,
        )?;
        if verify(&selected, &runtime, Some(&files))? != hash {
            return Err("manifest changed during repair".into());
        }
        repair = Some(files);
    }
    let receipt = dir.join("prestart.json");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .mode(0o600)
        .create_new(true)
        .open(&receipt)?;
    let stamp = Stamp {
        format: if is_native { 2 } else { 1 },
        source_commit: &build["sourceCommit"],
        manifest_sha256: hash,
        node: &runtime["node"],
        exec_path: &runtime["execPath"],
        completed_at: now()?,
        native_runtime: if is_native {
            runtime.clone()
        } else {
            json!({"target":runtime["target"],
            "napi":runtime["napi"],"sha256":runtime["sha256"]})
        },
        dependency_files: repair,
    };
    {
        let mut output = io::BufWriter::new(&mut file);
        serde_json::to_writer(&mut output, &stamp)?;
        output.flush()?;
    }
    file.sync_all()?;
    ready["nativePrestart"] = json!(digest(&receipt)?);
    write(&dir.join("ready.json"), &ready)?;
    Ok(
        json!({"phase":"ready","status":"ready","stageDirectory":name,"version":selected.meta["version"],
        "sourceCommit":build["sourceCommit"],"backendSha256":super::backend_digest(&build),
        "nativeSha256":build["files"][NATIVE]}),
    )
}

fn execute(job: &mut Job, tmp: &Path) -> Result<()> {
    let branch = super::release_branch();
    let dir = tempfile::Builder::new()
        .prefix("upgrade-")
        .tempdir_in(tmp)?;
    let name = dir
        .path()
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid staging path")?
        .to_owned();
    let local = env::var_os("QL_UPGRADE_FILE").is_some_and(|v| !v.is_empty());
    let terminal = if local
        || branch == "rust"
        || read_json::<Value>(&job.root.join("package.json"), 4 << 20)?["qinglongUpgradeFormat"]
            == 2
    {
        stage(job, dir.path(), branch, &name)?
    } else {
        if !job.state["upgradeTarget"].is_null() {
            return Err("checked release requires a native bundle".into());
        }
        legacy::stage_source(job, dir.path(), branch, &name)?
    };
    let state: Value = read_json(&job.root.join(JOB), 65536)?;
    if state["id"] != job.state["id"] || state["status"] != "running" {
        return Err("download lost ownership".into());
    }
    write(
        &tmp.join(format!("upgrade-ready-{branch}.json")),
        &json!({"directory":name}),
    )?;
    let _ = dir.keep();
    job.publish(terminal)
}

pub(crate) fn run() -> Result<()> {
    let root = PathBuf::from(env::var("QL_DIR")?);
    let tmp = root.join(".tmp");
    let (launch, guard) = lock::acquire_both(&tmp)?;
    let current = crate::panel::upgrade::status::status(&tmp)?;
    let target = env::var("QL_CHECKED_UPGRADE")
        .ok()
        .filter(|s| !s.is_empty());
    if matches!(
        current["status"].as_str(),
        Some("starting" | "running" | "restarting" | "ready")
    ) {
        if current["action"] != "download" || current["upgradeTarget"] != json!(target) {
            return Err("conflicting upgrade".into());
        }
        println!("{current}");
        return Ok(());
    }
    let state = json!({"id":uuid().ok_or("missing download token")?,"upgradeTarget":target,"action":"download","status":"starting",
        "phase":"downloading","startedAt":now()?});
    // The parent opened stderr with O_NOFOLLOW and checked it was a file.
    if unsafe { libc::ftruncate(libc::STDERR_FILENO, 0) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    write(&root.join(JOB), &state)?;
    println!("{state}");
    io::stdout().flush()?;
    drop(launch);
    // This dedicated worker and its children yield CPU to the live panel
    // and user tasks. A restricted nice operation does not invalidate a job.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::nice(10);
    }
    let mut job = Job { root, state };
    job.publish(json!({"status":"running","pid":std::process::id()}))?;
    let result = execute(&mut job, &tmp);
    if let Err(e) = result {
        eprintln!("{e}");
        job.publish(json!({"status":"failed","error":e.to_string()}))?;
    }
    drop(guard);
    Ok(())
}
