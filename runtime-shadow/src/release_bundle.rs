//! Consume the installed downloader's prestart receipt. The receipt binds
//! the successful dependency / SQLite probe to a specific runtime and payload.
use super::*;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Entry {
    File { mode: u32, sha256: String },
    Link { link: String },
}
pub(super) type Inventory = BTreeMap<String, Entry>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    format: u32,
    source_commit: String,
    lockfile_sha256: String,
    target: Value,
    node_minimum: String,
    node_api: u32,
    files: Inventory,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    format: u32,
    source_commit: String,
    manifest_sha256: String,
    node: String,
    exec_path: PathBuf,
    completed_at: u64,
    dependency_files: Option<Inventory>,
    native_runtime: Option<Value>,
}

fn metadata<T: serde::de::DeserializeOwned>(path: &Path) -> Result<(T, String)> {
    let raw = bytes(path, 64 << 20)?;
    let hash = ring::digest::digest(&ring::digest::SHA256, &raw);
    Ok((
        serde_json::from_slice(&raw)?,
        data_encoding::HEXLOWER.encode(hash.as_ref()),
    ))
}

fn at_least(actual: &str, minimum: &str) -> bool {
    fn parse(s: &str) -> Option<[u32; 3]> {
        let mut parts = s.trim_start_matches('v').split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        parts.next().is_none().then_some([major, minor, patch])
    }
    parse(actual)
        .zip(parse(minimum))
        .is_some_and(|(a, b)| a >= b)
}

fn check_runtime(receipt: &Receipt, runtime: &Value, manifest: &Manifest) -> Result<()> {
    let host = &runtime["target"];
    let target = &manifest.target;
    let node = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("node"))
        .find(|p| p.is_file())
        .ok_or("missing Node runtime")?;
    if node.canonicalize()? != receipt.exec_path
        || digest(&node)? != runtime["sha256"]
        || !at_least(&receipt.node, &manifest.node_minimum)
        || !runtime["napi"]
            .as_u64()
            .is_some_and(|n| n >= manifest.node_api as u64)
        || target["platform"] != "linux"
        || ["platform", "arch", "libc", "endianness", "armFloatAbi"]
            .iter()
            .any(|k| target[*k] != host[*k])
        || !at_least(
            host["libcVersion"].as_str().unwrap_or(""),
            target["libcMinimum"].as_str().unwrap_or(""),
        )
    {
        return Err("platform or runtime changed since prestart".into());
    }
    Ok(())
}

pub(super) fn inventory(stage: &Stage, root: &Path) -> Result<Option<Inventory>> {
    let manifest_path = stage.dir.join("bundle.json");
    let receipt_path = stage.dir.join("prestart.json");
    if stage.ready["bundle"] != true {
        if manifest_path.try_exists()?
            || receipt_path.try_exists()?
            || !stage.ready["nativePrestart"].is_null()
        {
            return Err("missing platform bundle flag".into());
        }
        return Ok(None);
    }
    let (mut manifest, manifest_hash) = metadata::<Manifest>(&manifest_path)?;
    let (receipt, receipt_hash) = metadata::<Receipt>(&receipt_path)?;
    if manifest.format != 2
        || manifest.node_api < 6
        || manifest.source_commit != stage.meta["sourceCommit"]
        || manifest.lockfile_sha256 != stage.build["lockfileSha256"]
        || receipt.format != 1
        || receipt.completed_at == 0
        || receipt.completed_at > 9_007_199_254_740_991
        || receipt.source_commit != manifest.source_commit
        || receipt.manifest_sha256 != manifest_hash
    {
        return Err("invalid bundle or stale prestart receipt".into());
    }
    match (&receipt.native_runtime, &stage.ready["nativePrestart"]) {
        (Some(runtime), Value::String(hash)) if receipt_hash == *hash => {
            check_runtime(&receipt, runtime, &manifest)?;
        }
        (None, Value::Null) => {
            // Already staged by an older downloader. Only the installed verifier
            // can attest that runtime, never load a verifier from the candidate.
            let verifier = root.join("cli/src/internal/maintenance/platformBundle.cjs");
            let status=std::process::Command::new("timeout")
                .args(["300","node","-e",r#"
                const [installed,source,assets]=process.argv.slice(1);
                require(installed).verifyStagedBundle({source,static:assets}).catch(()=>process.exitCode=1);
                "#]).arg(verifier).arg(&stage.source).arg(&stage.assets).status()?;
            if !status.success() {
                return Err("legacy prestart validation failed".into());
            }
        }
        _ => return Err("native prestart receipt changed".into()),
    }
    if let Some(deps) = receipt.dependency_files {
        let prefix = "source/node_modules/";
        if deps.is_empty() || deps.keys().any(|s| !s.starts_with(prefix)) {
            return Err("invalid repaired dependency inventory".into());
        }
        manifest.files.retain(|s, _| !s.starts_with(prefix));
        manifest.files.extend(deps);
    }
    Ok(Some(manifest.files))
}
