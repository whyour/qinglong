//! New Rust releases carry the build image's Node identity. The packager
//! validates its archived JS dependencies in that image. Never infer a
//! compatible local Node from a filename, or trust a staged JS verifier.
use super::super::{NATIVE, hex, regular};
use super::{Result, Stage, digest, package_key};
use serde_json::{Value, json};
use std::env;
use std::io::Read;
use std::process::{Command as Process, Stdio};

pub(crate) fn self_test() -> Result<()> {
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE probe(v INTEGER); INSERT INTO probe VALUES (42)")?;
    let value: i64 = db.query_row("SELECT v FROM probe", [], |r| r.get(0))?;
    let slot = crate::panel::native::next_subscription("0 * * * * *", 2_208_988_800_000);
    if value != 42 || slot != Some(2_208_988_860_000) {
        return Err("SQLite or calendar self-test failed".into());
    }
    println!(
        "{}",
        json!({"format":1, "target":package_key()?,
        "sourceCommit":option_env!("QL_RUST_SOURCE_COMMIT"), "sqlite":value,"slot":slot})
    );
    Ok(())
}

fn host_target() -> Result<Value> {
    let key = package_key()?;
    let (_, rest) = key.split_once('-').ok_or("missing platform")?;
    let (arch, libc) = rest.split_once('-').ok_or("missing libc")?;
    #[cfg(target_env = "gnu")]
    let version = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) }
        .to_str()?
        .to_owned();
    #[cfg(target_env = "musl")]
    let version = {
        // The statically linked worker must inspect the installed loader.
        let result = Process::new("ldd")
            .arg("--version")
            .env("LC_ALL", "C")
            .output()?;
        let text = String::from_utf8([result.stdout, result.stderr].concat())?;
        if !text.contains("musl") {
            return Err("missing system musl loader".into());
        }
        text.lines()
            .find_map(|l| l.strip_prefix("Version "))
            .ok_or("unknown musl version")?
            .trim()
            .to_owned()
    };
    #[cfg(not(any(target_env = "gnu", target_env = "musl")))]
    let version = String::new();
    let mut target = json!({"platform":"linux","arch":arch,"libc":libc,"libcVersion":version,
        "endianness":if cfg!(target_endian="little"){"LE"}else{"BE"}});
    if arch.starts_with("armv") {
        if !env!("QL_RUST_TARGET").ends_with("eabihf") {
            return Err("unsupported ARM float ABI".into());
        }
        target["armFloatAbi"] = json!("hard");
    }
    Ok(target)
}

pub(in super::super) fn runtime(stage: &Stage) -> Result<Option<Value>> {
    let Some(stamp) = stage.build.get("rustUpgrade") else {
        return Ok(None);
    };
    if stamp["format"] != 1
        || !hex(&stamp["nodeSha256"], 64)
        || !stamp["node"].is_string()
        || !stamp["napi"].is_u64()
    {
        return Err("invalid Rust upgrade profile".into());
    }
    let mut local = None;
    for dir in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        let path = dir.join("node");
        if !path.try_exists()? {
            continue;
        }
        let actual = path.canonicalize()?;
        regular(&actual)?;
        if digest(&actual)? != stamp["nodeSha256"] {
            // Different runtime: require the full compatibility probes.
            return Ok(None);
        }
        local = Some(actual);
        break;
    }
    let runtime = json!({"target":host_target()?,"node":stamp["node"],"napi":stamp["napi"],
        "execPath":local.unwrap_or_default(),"sha256":stamp["nodeSha256"],"rust":1,
        "backendSha256":stage.build["files"][NATIVE]});
    Ok(Some(runtime))
}

pub(super) fn prestart(stage: &Stage) -> Result<()> {
    let exe = stage.assets.join(NATIVE);
    regular(&exe)?;
    if digest(&exe)? != stage.build["files"][NATIVE] {
        return Err("candidate binary changed".into());
    }
    let work = tempfile::Builder::new()
        .prefix("prestart-")
        .tempdir_in(&stage.dir)?;
    let report = tempfile::tempfile()?;
    let status = Process::new("timeout")
        .args(["-k", "2", "30"])
        .arg(&exe)
        .arg("--upgrade-probe")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TZ", "UTC")
        .env("HOME", work.path())
        .env("TMPDIR", work.path())
        .current_dir(work.path())
        .stdin(Stdio::null())
        .stdout(report.try_clone()?)
        .status()?;
    if !status.success() {
        return Err("native upgrade probe failed".into());
    }
    use std::io::Seek;
    if report.metadata()?.len() > 4096 {
        return Err("oversize native report".into());
    }
    let mut input = report;
    input.rewind()?;
    let probe: Value = serde_json::from_reader(input.take(4097))?;
    if probe
        != json!({"format":1,"sourceCommit":stage.build["sourceCommit"],"target":package_key()?,
           "sqlite":42,"slot":2_208_988_860_000i64})
    {
        return Err("native upgrade probe identity mismatch".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn probe_checks_real_engine() {
        self_test().unwrap();
        assert!(package_key().unwrap().starts_with("linux-"));
    }
}
