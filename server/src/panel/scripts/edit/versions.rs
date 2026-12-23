//! Format 1 is shared with back/shared/scriptHistory.ts. Only previous
//! contents are stored. A mismatched head means an external edit.
use super::{Directory, Failure, HistoryError, Lock, PanelJson, Reply, failure, files};
use axum::{http::StatusCode, response::IntoResponse};
use chrono::{DateTime, SecondsFormat, Utc};
use ring::{
    digest::{self, SHA256},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, DirBuilder, File},
    io::{self, Read, Seek},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::SystemTime,
};

const MIB: usize = 1024 * 1024;
const VERSIONS: usize = 20;
const UNPACKED: usize = 8 * MIB;
const PACKED: usize = 2 * MIB;

#[derive(Clone, Copy)]
pub(super) enum Problem {
    Denied,
    Missing,
    NotFile,
    TooLarge,
    Corrupt,
    Gone,
    Conflict,
    Full,
}

impl Problem {
    pub(super) fn response(self, en: bool) -> Failure {
        self.with_hash(en, None)
    }
    fn with_hash(self, en: bool, digest: Option<String>) -> Failure {
        let (status, cn, english) = match self {
            Denied => (StatusCode::FORBIDDEN, "暂无权限", "Access denied"),
            Missing => (StatusCode::NOT_FOUND, "脚本不存在", "Script does not exist"),
            NotFile => (
                StatusCode::BAD_REQUEST,
                "请选择脚本文件",
                "Please select a script file",
            ),
            TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "历史版本仅支持不超过 1 MiB 的 UTF-8 文本脚本",
                "Version history only supports UTF-8 text scripts up to 1 MiB",
            ),
            Corrupt => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "历史版本读取失败，请检查历史文件",
                "Failed to read version history. Check the history file.",
            ),
            Gone => (
                StatusCode::NOT_FOUND,
                "历史版本不存在或已清理",
                "This history version does not exist or has been removed",
            ),
            Conflict => (
                StatusCode::CONFLICT,
                "文件已变化，请刷新历史版本后重试",
                "The file has changed. Refresh version history and try again.",
            ),
            Full => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "历史版本容量不足，无法安全保存",
                "Version history storage is full. The file cannot be saved safely.",
            ),
        };
        let mut value = json!({"code":status.as_u16(),"message":if en{english}else{cn}});
        if let Some(hash) = digest {
            value["historyUnavailable"] = json!(true);
            value["currentHash"] = json!(hash);
        }
        let mut out = (status, PanelJson(value)).into_response();
        if matches!(self, Corrupt) {
            out.extensions_mut().insert(HistoryError);
        }
        out
    }
}
use Problem::*;

fn now() -> String {
    DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn uuid() -> Result<String, Failure> {
    let mut bytes = [0; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| failure())?;
    bytes[6] = bytes[6] & 15 | 64;
    bytes[8] = bytes[8] & 63 | 128;
    let s = data_encoding::HEXLOWER.encode(&bytes);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..]
    ))
}

fn hash(s: &str) -> String {
    data_encoding::HEXLOWER.encode(digest::digest(&SHA256, s.as_bytes()).as_ref())
}

fn streaming_hash(input: &mut File) -> io::Result<String> {
    input.rewind()?;
    let mut context = digest::Context::new(&SHA256);
    let mut chunk = [0u8; 65536];
    loop {
        let n = input.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        context.update(&chunk[..n]);
    }
    Ok(data_encoding::HEXLOWER.encode(context.finish().as_ref()))
}

fn text(input: &mut File) -> io::Result<Option<String>> {
    if input.metadata()?.len() > MIB as u64 {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    input.take(MIB as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MIB || bytes.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(bytes).ok())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Version {
    id: String,
    created_at: String,
    source: Source,
    hash: String,
    content: String,
}
#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Source {
    Baseline,
    Save,
    Restore,
    External,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Head {
    hash: String,
    created_at: String,
    source: Source,
}
#[derive(Serialize, Deserialize)]
struct Archive {
    format: u8,
    path: String,
    versions: Vec<Version>,
    #[serde(skip_serializing_if = "Option::is_none")]
    head: Option<Head>,
}

impl Archive {
    fn empty(relative: &str) -> Self {
        Self {
            format: 1,
            path: relative.to_owned(),
            versions: vec![],
            head: None,
        }
    }

    fn decode(bytes: &[u8], relative: &str) -> Option<Self> {
        let mut data = Vec::new();
        brotli::Decompressor::new(bytes, 4096)
            .take(UNPACKED as u64 + 1)
            .read_to_end(&mut data)
            .ok()?;
        if data.len() > UNPACKED {
            return None;
        }
        let a: Self = serde_json::from_slice(&data).ok()?;
        if a.format != 1
            || a.path != relative
            || a.versions.len() > VERSIONS
            || a.versions
                .iter()
                .any(|v| v.content.len() > MIB || hash(&v.content) != v.hash)
        {
            return None;
        }
        Some(a)
    }

    fn pack(&mut self, en: bool) -> Result<Vec<u8>, Failure> {
        while self.versions.len() > VERSIONS {
            self.versions.remove(0);
        }
        loop {
            let plain = serde_json::to_vec(self).map_err(|_| failure())?;
            if plain.len() <= UNPACKED {
                let mut packed = Vec::new();
                brotli::CompressorReader::new(&plain[..], 4096, 4, 22)
                    .take(PACKED as u64 + 1)
                    .read_to_end(&mut packed)
                    .map_err(|_| failure())?;
                if packed.len() <= PACKED {
                    return Ok(packed);
                }
            }
            if self.versions.len() <= 1 {
                return Err(Full.response(en));
            }
            self.versions.remove(0);
        }
    }

    fn version(&self, id: &str, en: bool) -> Result<&Version, Failure> {
        self.versions
            .iter()
            .find(|v| v.id == id)
            .ok_or_else(|| Gone.response(en))
    }

    fn record(
        &mut self,
        current: String,
        current_hash: String,
        content: &str,
        source: Source,
    ) -> Result<(), Failure> {
        if !self.versions.last().is_some_and(|v| v.hash == current_hash) {
            let head = self.head.take().filter(|v| v.hash == current_hash);
            let fallback = if self.versions.is_empty() {
                Source::Baseline
            } else {
                Source::External
            };
            self.versions.push(Version {
                id: uuid()?,
                source: head.as_ref().map_or(fallback, |h| h.source),
                created_at: head.map_or_else(now, |h| h.created_at),
                hash: current_hash,
                content: current,
            });
        }
        self.head = Some(Head {
            hash: hash(content),
            created_at: now(),
            source,
        });
        Ok(())
    }
}

fn load(dir: &Directory, relative: &str, en: bool) -> Result<(Archive, Option<Vec<u8>>), Failure> {
    let path = dir.path().join(format!("{}.br", hash(relative)));
    let mut bytes = Vec::new();
    match files::regular(&path) {
        Ok(file) => file
            .take(PACKED as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Corrupt.response(en))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok((Archive::empty(relative), None));
        }
        Err(_) => return Err(Corrupt.response(en)),
    };
    if bytes.len() > PACKED {
        return Err(Corrupt.response(en));
    }
    let a = Archive::decode(&bytes, relative).ok_or_else(|| Corrupt.response(en))?;
    Ok((a, Some(bytes)))
}

pub(super) fn read(
    data: &Path,
    relative: &str,
    input: &mut File,
    id: Option<&str>,
    en: bool,
) -> Reply {
    let current = text(input)
        .map_err(|_| failure())?
        .ok_or_else(|| TooLarge.response(en))?;
    let current_hash = hash(&current);
    let archive = match Directory::open(data, Path::new("script-history")) {
        Ok(dir) => load(&dir, relative, en)?.0,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Archive::empty(relative),
        Err(_) => return Err(Corrupt.response(en)),
    };
    let result = if let Some(id) = id {
        json!({"version":archive.version(id,en)?,"current":current,"currentHash":current_hash})
    } else {
        let versions = archive
            .versions
            .iter()
            .rev()
            .map(|v| {
                json!({
                    "id":v.id,"createdAt":v.created_at,"source":v.source,"hash":v.hash,
                    "size":v.content.len(),"identical":v.hash==current_hash,
                })
            })
            .collect::<Vec<_>>();
        json!({"versions":versions,"currentHash":current_hash,"limit":VERSIONS})
    };
    Ok(PanelJson(json!({"code":200,"data":result})))
}

fn evictions(file: &Path, size: usize) -> io::Result<Vec<PathBuf>> {
    let mut entries = Vec::new();
    let mut total = size as u64;
    for item in fs::read_dir(file.parent().unwrap())? {
        let item = item?;
        let path = item.path();
        let name = item.file_name();
        let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(".br")) else {
            continue;
        };
        if path == file
            || stem.len() != 64
            || !stem
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        entries.push((meta.modified()?, path, meta.len()));
        total = total.saturating_add(meta.len());
    }
    entries.sort_unstable();
    let mut victims = Vec::new();
    let mut n = entries.len();
    for (_, path, size) in entries {
        if n < 1000 && total <= 32 * MIB as u64 {
            break;
        }
        victims.push(path);
        total -= size;
        n -= 1;
    }
    Ok(victims)
}

// Publish history first. On a failed script rename restore the old bytes,
// and never evict another script's archive until both writes have succeeded.
fn store(
    path: &Path,
    packed: &[u8],
    previous: Option<&[u8]>,
    locks: &[Lock],
    commit: impl FnOnce() -> io::Result<()>,
) -> io::Result<bool> {
    let victims = evictions(path, packed.len())?;
    files::publish(path, packed, None, 0o600, locks)?;
    if let Err(e) = commit() {
        files::check(locks)?;
        match previous {
            Some(bytes) => files::publish(path, bytes, None, 0o600, locks)?,
            None => fs::remove_file(path)?,
        }
        return Err(e);
    }
    let mut pending = false;
    for victim in victims {
        if files::check(locks).is_err() {
            return Ok(true);
        }
        if let Err(e) = fs::remove_file(victim)
            && e.kind() != io::ErrorKind::NotFound
        {
            pending = true;
        }
    }
    Ok(pending)
}

pub(super) enum Change<'a> {
    Save(&'a str, bool),
    Restore(&'a str),
}

pub(super) struct Script<'a> {
    pub data: &'a Path,
    pub relative: &'a str,
    pub path: &'a Path,
    pub source: Option<&'a super::Backup>,
    pub input: File,
    pub en: bool,
}

impl Script<'_> {
    pub(super) fn save(
        mut self,
        change: Change<'_>,
        expected: &str,
        locks: &mut Vec<Lock>,
    ) -> Reply {
        let en = self.en;
        let meta = self.input.metadata().map_err(|_| failure())?;
        let current = text(&mut self.input).map_err(|_| failure())?;
        if let Change::Save(content, skip) = change {
            if current.is_none() || content.len() > MIB || content.contains('\0') {
                let digest = streaming_hash(&mut self.input).map_err(|_| failure())?;
                if !skip {
                    return Err(TooLarge.with_hash(en, Some(digest)));
                }
                if expected != digest {
                    return Err(Conflict.response(en));
                }
                files::publish(self.path, content.as_bytes(), Some(&meta), 0o644, locks)
                    .map_err(|_| failure())?;
                return Ok(PanelJson(
                    json!({"code":200,"data":{"content":content,"changed":true,"historyRecorded":false}}),
                ));
            }
        }
        let current = current.ok_or_else(|| TooLarge.response(en))?;
        let current_hash = hash(&current);
        if !matches!(change, Change::Save(_, false)) && expected != current_hash {
            return Err(Conflict.response(en));
        }
        let unchanged = || {
            Ok(PanelJson(
                json!({"code":200,"data":{"content":current,"changed":false}}),
            ))
        };
        if matches!(change,Change::Save(s,_) if s==current) {
            return unchanged();
        }
        let root = self.data.join("script-history");
        if let Err(e) = DirBuilder::new().mode(0o700).create(&root)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(failure());
        }
        locks.push(Lock::script(self.data.join("script-history.lock")).map_err(|_| failure())?);
        let dir = Directory::open(self.data, Path::new("script-history"))
            .map_err(|_| Corrupt.response(en))?;
        let unchanged_files = || {
            files::unchanged(self.path, &meta) && self.source.is_none_or(|source| source.intact())
        };
        if !unchanged_files() {
            return Err(Conflict.response(en));
        }
        let (mut archive, previous) = load(&dir, self.relative, en)?;
        let (content, source) = match change {
            Change::Save(s, _) => (s.to_owned(), Source::Save),
            Change::Restore(id) => (archive.version(id, en)?.content.clone(), Source::Restore),
        };
        if content == current {
            return unchanged();
        }
        if content.len() > MIB || content.contains('\0') {
            return Err(TooLarge.response(en));
        }
        archive.record(current, current_hash, &content, source)?;
        let packed = archive.pack(en)?;
        let path = dir.path().join(format!("{}.br", hash(self.relative)));
        let draft = files::stage(self.path, content.as_bytes(), Some(&meta), 0o644)
            .map_err(|_| failure())?;
        let pending = store(&path, &packed, previous.as_deref(), locks, || {
            files::check(locks)?;
            if !unchanged_files() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            draft.persist(self.path)?;
            Ok(())
        })
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                Conflict.response(en)
            } else {
                failure()
            }
        })?;
        Ok(PanelJson(
            json!({"code":200,"data":{"content":content,"changed":true,"historyRecorded":true,"cleanupPending":pending}}),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_commit_restores_bytes_without_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join(format!("{}.br", "a".repeat(64)));
        File::create(&victim)
            .unwrap()
            .set_len(32 * MIB as u64)
            .unwrap();
        let path = dir.path().join("new.br");
        for old in [None, Some(&b"before"[..])] {
            if let Some(bytes) = old {
                fs::write(&path, bytes).unwrap();
            }
            assert!(
                store(&path, b"after", old, &[], || Err(
                    io::ErrorKind::PermissionDenied.into()
                ))
                .is_err()
            );
            assert_eq!(fs::read(&path).ok().as_deref(), old);
            assert!(victim.exists());
        }
        assert!(!store(&path, b"after", Some(b"before"), &[], || Ok(())).unwrap());
        assert!(!victim.exists());
    }

    #[test]
    fn archive_rejects_invalid_hash_and_path() {
        let mut a = Archive::empty("中文.js");
        a.record("old".into(), hash("old"), "new", Source::Save)
            .unwrap();
        let packed = a.pack(false).unwrap();
        assert!(Archive::decode(&packed, "wrong").is_none());
        assert!(Archive::decode(&packed, "中文.js").is_some());
        a.versions[0].content.push('x');
        assert!(Archive::decode(&a.pack(false).unwrap(), "中文.js").is_none());
    }
}
