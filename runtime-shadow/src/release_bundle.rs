//! Consume the installed downloader's prestart receipt. The receipt binds
//! the successful dependency / SQLite probe to a specific runtime and payload.
use super::Inventory;
use super::*;
use serde::Deserialize;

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

// Hash the exact byte stream deserialized, including trailing whitespace.
fn metadata<T: serde::de::DeserializeOwned>(path: &Path) -> Result<(T, String)> {
    use ring::digest::{Context, SHA256};
    struct Hashed<R>(R, Context);
    impl<R: Read> Read for Hashed<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1.update(&buf[..n]);
            Ok(n)
        }
    }
    let mut input = Hashed(regular(path)?.take((64 << 20) + 1), Context::new(&SHA256));
    let item = serde_json::from_reader(io::BufReader::with_capacity(32768, &mut input))?;
    if input.0.limit() == 0 {
        return Err("oversize bundle metadata".into());
    }
    Ok((
        item,
        data_encoding::HEXLOWER.encode(input.1.finish().as_ref()),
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

fn check_runtime(
    node_version: &str,
    exec_path: &Path,
    runtime: &Value,
    manifest: &Manifest,
) -> Result<()> {
    let host = &runtime["target"];
    let target = &manifest.target;
    let node = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("node"))
        .find(|p| p.is_file())
        .ok_or("missing Node runtime")?;
    if node.canonicalize()? != exec_path
        || digest(&node)? != runtime["sha256"]
        || !at_least(node_version, &manifest.node_minimum)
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
    let (manifest, manifest_hash) = metadata::<Manifest>(&manifest_path)?;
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
            check_runtime(&receipt.node, &receipt.exec_path, runtime, &manifest)?;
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
        manifest.files.replace_dependencies(&deps)?;
    }
    Ok(Some(manifest.files))
}

pub(super) fn verify_download(
    stage: &Stage,
    runtime: &Value,
    repair: Option<&Inventory>,
) -> Result<(Inventory, String)> {
    let (manifest, hash) = metadata::<Manifest>(&stage.dir.join("bundle.json"))?;
    if manifest.format != 2
        || manifest.node_api < 6
        || manifest.source_commit != stage.build["sourceCommit"]
        || manifest.lockfile_sha256 != stage.build["lockfileSha256"]
    {
        return Err("invalid bundle manifest".into());
    }
    check_runtime(
        runtime["node"].as_str().ok_or("missing node version")?,
        Path::new(runtime["execPath"].as_str().ok_or("missing node path")?),
        runtime,
        &manifest,
    )?;
    if let Some(files) = repair {
        manifest.files.replace_dependencies(files)?;
    }
    Ok((manifest.files, hash))
}

#[cfg(test)]
mod bench {
    use super::*;

    #[test]
    #[ignore = "run in a fresh process with QL_MANIFEST_BENCH pointing to the same generated fixture"]
    fn manifest_memory() {
        let path = PathBuf::from(env::var_os("QL_MANIFEST_BENCH").unwrap());
        let before = Instant::now();
        let (count, hash) = if env::var_os("QL_MANIFEST_OLD").is_some() {
            #[derive(Deserialize)]
            struct Previous {
                files: std::collections::BTreeMap<String, Entry>,
            }
            let raw = bytes(&path, 64 << 20).unwrap();
            let hash = ring::digest::digest(&ring::digest::SHA256, &raw);
            let old: Previous = serde_json::from_slice(&raw).unwrap();
            std::hint::black_box(&raw);
            (
                old.files.len(),
                data_encoding::HEXLOWER.encode(hash.as_ref()),
            )
        } else {
            let (manifest, hash) = metadata::<Manifest>(&path).unwrap();
            (manifest.files.count().unwrap(), hash)
        };
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let peak = status.lines().find(|s| s.starts_with("VmHWM:")).unwrap();
        println!(
            "MANIFEST {count} {hash} {} {peak}",
            before.elapsed().as_millis()
        );
    }
}
