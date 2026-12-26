//! Unpack into a fresh private directory. No archive member may be followed
//! as a symlink. Tar metadata, number of entries and total output are bounded.
use super::{Entry, Inventory, Result, regular};
use std::io::BufReader;
use std::io::Read;
#[cfg(test)]
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;
use std::time::Instant;
use std::{fs, io};
use tar::Archive;

fn safe_name(s: &str) -> bool {
    s.len() <= 4096 && !s.contains('\\') && !s.bytes().any(|b| b.is_ascii_control())
}

fn safe_link(name: &str, link: &str) -> bool {
    if !safe_name(link)
        || link.is_empty()
        || link.starts_with('/')
        || !name.starts_with("qinglong/source/")
    {
        return false;
    }
    let mut depth = name.split('/').count() - 3;
    for part in link.split('/') {
        match part {
            "" | "." => {}
            ".." if depth > 0 => depth -= 1,
            ".." => return false,
            _ => depth += 1,
        }
    }
    true
}

#[derive(Default)]
struct Extended {
    path: Option<String>,
    link: Option<String>,
    size: Option<u64>,
}

fn assign<T>(slot: &mut Option<T>, value: T) -> Result<()> {
    if slot.replace(value).is_some() {
        return Err("duplicate archive extension".into());
    }
    Ok(())
}

pub(super) fn extract(archive: &Path, dir: &Path) -> Result<()> {
    let gz = flate2::read::MultiGzDecoder::new(BufReader::new(regular(archive)?));
    unpack(gz, dir).map_err(|e| {
        if e.downcast_ref::<io::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::InvalidData
            )
        }) {
            format!("Z_BUF_ERROR: incomplete upgrade archive: {e}").into()
        } else {
            e
        }
    })
}

// On a small cgroup, thousands of inode and page-cache allocations in a
// burst can stall the independent task runner in direct reclaim. Limit each
// burst only while close to the memory limit. Do not accumulate
// unused credit during stalls or extend this to the HTTP process.
pub(super) struct ExtractionBudget {
    limit: u64,
    started: Instant,
    files: u64,
    bytes: u64,
}

impl ExtractionBudget {
    fn read(name: &str) -> Option<u64> {
        fs::read_to_string(Path::new("/sys/fs/cgroup").join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
    pub(super) fn new() -> Option<Self> {
        let limit = Self::read("memory.max")?;
        Some(Self {
            limit,
            started: Instant::now(),
            files: 0,
            bytes: 0,
        })
    }
    // memory.current includes filesystem cache. Keep shmem and pending
    // writes charged, and yield briefly even when the rest is clean: page
    // reclaim and metadata allocation still compete with the task runner.
    fn pressure_slice(limit: u64, used: u64, stats: &str) -> Option<Duration> {
        let field = |key: &str| {
            let mut words = stats.lines().find_map(|line| {
                let mut words = line.split_whitespace();
                (words.next()? == key).then_some(words)
            })?;
            words.next()?.parse::<u64>().ok()
        };
        let clean = field("file")?
            .checked_sub(field("shmem")?)?
            .checked_sub(field("file_dirty")?)?
            .checked_sub(field("file_writeback")?)?;
        // cgroup counters are sampled separately and may be inconsistent.
        let charged = used.checked_sub(clean)?;
        let ms = if charged >= limit - limit / 8 {
            100
        } else if charged >= limit - limit / 4 {
            35
        } else {
            12
        };
        Some(Duration::from_millis(ms))
    }

    pub(super) fn account(&mut self, size: u64, member: bool) {
        self.files += u64::from(member);
        self.bytes += size;
        // Scale both metadata and output with the cgroup budget. At 512 MiB
        // this allows 96 files or 2 MiB per slice under memory pressure.
        if self.files < (self.limit >> 24).max(1) * 3
            && self.bytes < (self.limit >> 8).clamp(64 << 10, 2 << 20)
        {
            return;
        }
        if let Some(used) = Self::read("memory.current")
            && used >= self.limit - self.limit / 8
        {
            let slice = fs::read_to_string("/sys/fs/cgroup/memory.stat")
                .ok()
                .and_then(|stats| Self::pressure_slice(self.limit, used, &stats))
                .unwrap_or(Duration::from_millis(100));
            if let Some(delay) = slice.checked_sub(self.started.elapsed()) {
                std::thread::sleep(delay);
            }
        }
        self.started = Instant::now();
        self.files = 0;
        self.bytes = 0;
    }
}

// Preserve io::copy's fast path without a memory controller. Under a
// finite cgroup limit the largest member cannot consume a whole extra
// file of burst credit. Charge only bytes actually written.
pub(super) fn copy_limited(
    input: &mut impl Read,
    output: &mut fs::File,
    budget: &mut Option<ExtractionBudget>,
) -> Result<u64> {
    let Some(budget) = budget else {
        return Ok(io::copy(input, output)?);
    };
    let mut total = 0;
    let chunk = (budget.limit >> 8).clamp(64 << 10, 2 << 20);
    loop {
        let left = chunk.saturating_sub(budget.bytes).max(1);
        let n = io::copy(&mut input.by_ref().take(left), output)?;
        budget.account(n, false);
        total += n;
        if n < left {
            return Ok(total);
        }
    }
}

fn unpack(reader: impl Read, dir: &Path) -> Result<()> {
    let mut budget = ExtractionBudget::new();
    let mut ar = Archive::new(reader.take((2560u64 << 20) + 1));
    let mut extensions = Extended::default();
    let mut total = 0u64;
    // The same on-disk index used for manifest checks detects duplicate
    // paths without retaining arbitrary archive names on the Rust heap.
    let names = Inventory::new()?;
    let mut count = 0;
    let mut pending = false;
    for (i, entry) in ar.entries()?.raw(true).enumerate() {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let size = entry.size();
        if i >= 400000 {
            return Err("archive exceeds header limit".into());
        }
        if kind.is_pax_local_extensions() || kind.is_gnu_longname() || kind.is_gnu_longlink() {
            if size > 65536 {
                return Err("oversize archive extension".into());
            }
            pending = true;
            if kind.is_pax_local_extensions() {
                for pair in entry.pax_extensions()?.ok_or("missing PAX data")? {
                    let pair = pair?;
                    match pair.key()? {
                        "path" => assign(&mut extensions.path, pair.value()?.to_owned())?,
                        "linkpath" => assign(&mut extensions.link, pair.value()?.to_owned())?,
                        "size" => assign(&mut extensions.size, pair.value()?.parse()?)?,
                        k if k.starts_with("GNU.sparse") => {
                            return Err("unsupported sparse entry".into());
                        }
                        _ => {}
                    }
                }
            } else {
                let mut v = String::new();
                entry.read_to_string(&mut v)?;
                if v.ends_with('\0') {
                    v.pop();
                }
                assign(
                    if kind.is_gnu_longname() {
                        &mut extensions.path
                    } else {
                        &mut extensions.link
                    },
                    v,
                )?;
            }
            continue;
        }
        let extended = std::mem::take(&mut extensions);
        pending = false;
        count += 1;
        if count > 200000 || size > (2u64 << 30) - total || extended.size.is_some_and(|s| s != size)
        {
            return Err("archive exceeds extraction limits".into());
        }
        total += size;
        if let Some(b) = &mut budget {
            b.account(0, true);
        }
        let raw = match extended.path {
            Some(name) => name,
            None => String::from_utf8(entry.header().path_bytes().into_owned())?,
        };
        let name = if kind.is_dir() {
            raw.strip_suffix('/').unwrap_or(&raw)
        } else {
            &raw
        };
        if !safe_name(name)
            || name.split('/').any(|p| matches!(p, "" | "." | ".."))
            || name.split('/').count() > 130
            || !(name == "qinglong" || name.starts_with("qinglong/"))
            || (!kind.is_file() && size != 0)
            || (!kind.is_symlink() && extended.link.is_some())
        {
            return Err("unsafe bundle archive entry".into());
        }
        let dest = dir.join(name);
        let item = if kind.is_symlink() {
            let link = match extended.link {
                Some(link) => link,
                None => String::from_utf8(
                    entry
                        .header()
                        .link_name_bytes()
                        .ok_or("missing link")?
                        .into_owned(),
                )?,
            };
            if !safe_link(name, &link) {
                return Err("unsafe bundle symlink".into());
            }
            Entry::Link { link }
        } else {
            Entry::File {
                mode: 0,
                sha256: String::new(),
            }
        };
        names.add(name, item)?;
        fs::create_dir_all(dest.parent().ok_or("missing archive parent")?)?;
        if kind.is_dir() {
            fs::create_dir_all(&dest)?;
        } else if kind.is_file() {
            let mode = entry.header().mode()? & 0o777;
            let mut output = fs::File::create_new(&dest)?;
            if copy_limited(&mut entry, &mut output, &mut budget)? != size {
                return Err("Z_BUF_ERROR: truncated member".into());
            }
            output.set_permissions(fs::Permissions::from_mode(mode))?;
        } else if !kind.is_symlink() {
            return Err("unsupported archive member".into());
        }
    }
    if pending || count == 0 {
        return Err("incomplete tar payload".into());
    }
    // tar stops at the first zero header. Drain the gzip stream so a damaged
    // CRC, truncated footer or a second payload cannot silently pass.
    let mut remaining = ar.into_inner();
    let mut buf = [0u8; 8192];
    let mut padding = 0;
    loop {
        let n = remaining.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if buf[..n].iter().any(|b| *b != 0) {
            return Err("unexpected trailing archive data".into());
        }
        padding += n;
    }
    if remaining.limit() == 0 || padding < 512 {
        return Err("Z_BUF_ERROR: invalid archive footer".into());
    }
    names.create_links(dir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(entries: &[(&str, Option<&str>)]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, link) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(0);
            if let Some(target) = link {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_link_name(target).unwrap();
            }
            header.set_cksum();
            tar.append_data(&mut header, name, io::empty()).unwrap();
        }
        tar.into_inner().unwrap()
    }
    #[test]
    fn cannot_hide_members_under_links_or_overwrite_files() {
        let file = ("qinglong/source/file", None);
        let child = ("qinglong/source/link/file", None);
        let link = ("qinglong/source/link", Some("dir"));
        for entries in [
            vec![file, file],
            vec![link, child],
            vec![child, link],
            vec![("outside", None)],
            vec![("qinglong/source/link", Some("../outside"))],
        ] {
            let tmp = tempfile::tempdir().unwrap();
            assert!(unpack(fixture(&entries).as_slice(), tmp.path()).is_err());
        }
        assert!(safe_link("qinglong/source/node_modules/p/q", "../s"));
        assert!(!safe_link("qinglong/source/x", "/tmp/x"));
    }

    #[test]
    fn large_member_crosses_several_budget_windows() {
        let mut budget = Some(ExtractionBudget {
            limit: 256 << 20,
            started: Instant::now(),
            files: 0,
            bytes: 0,
        });
        let data = vec![42; (3 << 20) + 87];
        let mut file = tempfile::tempfile().unwrap();
        let written = copy_limited(&mut data.as_slice(), &mut file, &mut budget).unwrap();
        assert_eq!(written, data.len() as u64);
        assert_eq!(budget.unwrap().bytes, 87);
        use std::io::Seek;
        file.rewind().unwrap();
        let mut content = Vec::new();
        file.read_to_end(&mut content).unwrap();
        assert_eq!(content, data);
    }

    #[test]
    fn only_clean_file_cache_reduces_backoff() {
        let slice = |stats: &str| ExtractionBudget::pressure_slice(256, 256, stats);
        for (dirty, ms) in [(0, 12), (32, 35), (64, 100)] {
            let stats = format!("file 128\nshmem 16\nfile_dirty {dirty}\nfile_writeback 16\n");
            assert_eq!(slice(&stats), Some(Duration::from_millis(ms)));
        }
        assert_eq!(slice("file 120\nshmem 16\nfile_dirty 0"), None);
        assert_eq!(
            slice("file 8\nshmem 9\nfile_dirty 0\nfile_writeback 0"),
            None
        );
        assert_eq!(
            slice("file 257\nshmem 0\nfile_dirty 0\nfile_writeback 0"),
            None
        );
        assert_eq!(
            slice("file x\nshmem 0\nfile_dirty 0\nfile_writeback 0"),
            None
        );
    }

    #[test]
    fn truncated_gzip_footer_is_rejected() {
        use flate2::{Compression, write::GzEncoder};
        let tmp = tempfile::tempdir().unwrap();
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&fixture(&[("qinglong/source/file", None)]))
            .unwrap();
        let mut data = gz.finish().unwrap();
        data.pop();
        let archive = tmp.path().join("input");
        fs::write(&archive, data).unwrap();
        assert!(extract(&archive, tmp.path()).is_err());
    }
}
