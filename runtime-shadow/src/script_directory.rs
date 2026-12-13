//! Mirror the script browser's UTF-16 cursors and nanosecond directory stamps.
use super::{
    BLOCKED, Directory, Failure, PanelJson, Reply, failure, forbidden, invalid, param, relative,
    unknown,
};
use axum::{http::StatusCode, response::IntoResponse};
use serde_json::{Value, json};
use std::{cmp::Ordering, fs, io, os::unix::fs::MetadataExt, path::Path, time::UNIX_EPOCH};

#[derive(Clone, Copy)]
pub(super) enum Browser {
    Scripts,
    Logs,
}
impl Browser {
    fn blocked(self) -> &'static [&'static str] {
        match self {
            Self::Scripts => &BLOCKED,
            Self::Logs => &[".tmp"],
        }
    }
    fn order(self, folder: bool, cmp: Ordering) -> Ordering {
        if matches!(self, Self::Logs) && !folder {
            cmp.reverse()
        } else {
            cmp
        }
    }
}
const PAGE: usize = 50;
const SCAN: usize = 512;

fn denied() -> Failure {
    (
        StatusCode::FORBIDDEN,
        PanelJson(json!({"code":403,"message":"Invalid directory"})),
    )
        .into_response()
}

fn directory(browser: Browser, root: &Path, parent: &str) -> Result<Option<Directory>, Failure> {
    let path = relative(parent).ok_or_else(denied)?;
    if (!parent.is_empty() && path.as_os_str().is_empty())
        || path.iter().any(|part| {
            browser
                .blocked()
                .contains(&part.to_string_lossy().to_lowercase().as_str())
        })
    {
        return Err(denied());
    }
    match Directory::open(root, &path) {
        Ok(d) => Ok(Some(d)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => {
            // A plain file has no directory version. A symlink is forbidden,
            // including when a cached directory has just been replaced.
            let mut current = Directory::open(root, Path::new("")).map_err(|_| denied())?;
            for name in &path {
                let info = fs::symlink_metadata(current.path().join(name)).map_err(|_| denied())?;
                if info.is_symlink() {
                    return Err(denied());
                }
                if !info.is_dir() {
                    return Ok(None);
                }
                current = Directory::open(&current.path().join(name), Path::new(""))
                    .map_err(|_| denied())?;
            }
            Err(denied())
        }
        Err(_) => Err(denied()),
    }
}

fn version(directory: Option<&Directory>) -> Result<Option<String>, Failure> {
    let Some(dir) = directory else {
        return Ok(None);
    };
    let m = dir.0.metadata().map_err(|_| failure())?;
    let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
    Ok(Some(format!(
        "{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        ns(m.mtime(), m.mtime_nsec()),
        ns(m.ctime(), m.ctime_nsec())
    )))
}

pub(super) fn check(root: &Path, values: &Value) -> Reply {
    check_for(Browser::Scripts, root, values)
}
pub(super) fn check_for(browser: Browser, root: &Path, values: &Value) -> Reply {
    let error = |what: &str| invalid("body", "", format!("\"value\" {what}"));
    let list = values.as_array().ok_or_else(|| error("must be an array"))?;
    if list.is_empty() {
        return Err(error("must contain at least 1 items"));
    }
    if list.len() > 128 {
        return Err(error("must contain less than or equal to 128 items"));
    }
    let mut current = true;
    for (idx, item) in list.iter().enumerate() {
        let bad = || {
            invalid(
                "body",
                &idx.to_string(),
                format!("\"[{idx}]\" must contain 2 items"),
            )
        };
        let Some([Value::String(path), expected]) = item.as_array().map(Vec::as_slice) else {
            return Err(bad());
        };
        if path.encode_utf16().count() > 4096
            || !(expected.is_null()
                || expected
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= 128))
        {
            return Err(bad());
        }
        match directory(browser, root, path) {
            Ok(d) => current &= version(d.as_ref())?.as_deref() == expected.as_str(),
            Err(e) if e.status() == StatusCode::FORBIDDEN => current = false,
            Err(e) => return Err(e),
        }
    }
    Ok(PanelJson(json!({"code":200,"current":current})))
}

fn compare(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

struct Entry {
    name: String,
    folder: bool,
}
impl Entry {
    fn key(&self, parent: &str) -> String {
        Path::new(parent)
            .join(&self.name)
            .to_string_lossy()
            .into_owned()
    }
    fn cursor(&self) -> String {
        format!("{}{}", if self.folder { '0' } else { '1' }, self.name)
    }
    fn row(&self, dir: &Directory, parent: &str) -> Option<Value> {
        let key = self.key(parent);
        if self.folder {
            Some(
                json!({"title":self.name,"parent":parent,"key":key,"type":"directory","isLeaf":false}),
            )
        } else {
            let m = fs::symlink_metadata(dir.path().join(&self.name)).ok()?;
            m.is_file().then(||json!({"title":self.name,"parent":parent,"key":key,"type":"file","isLeaf":true,"size":m.len()}))
        }
    }
}

fn entries(
    browser: Browser,
    dir: &Directory,
    folders: bool,
    legacy: bool,
) -> Result<Vec<Entry>, Failure> {
    let mut items = vec![];
    for result in fs::read_dir(dir.path()).map_err(|_| failure())? {
        let entry = result.map_err(|_| failure())?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if if legacy {
            browser.blocked().contains(&name.as_str())
        } else {
            browser.blocked().contains(&name.to_lowercase().as_str())
        } {
            continue;
        }
        let kind = entry.file_type().map_err(|_| failure())?;
        if kind.is_dir() || (!folders && kind.is_file()) {
            items.push(Entry {
                name,
                folder: kind.is_dir(),
            });
        }
    }
    Ok(items)
}

struct Page<'a> {
    browser: Browser,
    root: &'a Path,
    folders: bool,
    search: String,
    versions: Vec<Value>,
    data: Vec<Value>,
    next: Option<String>,
    visited: usize,
}

impl Page<'_> {
    fn open(&mut self, parent: &str) -> Result<Option<Directory>, Failure> {
        let dir = directory(self.browser, self.root, parent)?;
        self.versions.push(json!([parent, version(dir.as_ref())?]));
        Ok(dir)
    }

    fn list(&mut self, parent: &str, after: &str) -> Result<(), Failure> {
        let Some(dir) = self.open(parent)? else {
            return Ok(());
        };
        let mut items = entries(self.browser, &dir, self.folders, false)?;
        items.sort_by(|a, b| {
            b.folder
                .cmp(&a.folder)
                .then_with(|| self.browser.order(a.folder, compare(&a.name, &b.name)))
        });
        let mut cursor = None;
        for entry in items {
            let key = entry.cursor();
            if !after.is_empty()
                && (if key.as_bytes()[0] == after.as_bytes()[0] {
                    self.browser.order(entry.folder, compare(&key, after))
                } else {
                    compare(&key, after)
                }) != Ordering::Greater
            {
                continue;
            }
            if self.data.len() == PAGE {
                self.next = cursor;
                break;
            }
            if let Some(row) = entry.row(&dir, parent) {
                self.data.push(row);
            }
            cursor = Some(key);
        }
        Ok(())
    }

    // Keep the last visited key even when the first 512 entries contain no match.
    fn walk(&mut self, parent: &str, resume: &[&str], depth: usize) -> Result<(), Failure> {
        if depth > 256 {
            return Err(failure());
        }
        let dir = match self.open(parent) {
            Ok(Some(d)) => d,
            Ok(None) => return Ok(()),
            Err(e) if depth != 0 && e.status() == StatusCode::FORBIDDEN => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut items = entries(self.browser, &dir, self.folders, false)?;
        items.sort_by(|a, b| compare(&a.name, &b.name));
        for entry in items {
            let cmp = resume.first().map(|part| compare(&entry.name, part));
            if cmp == Some(Ordering::Less) {
                continue;
            }
            let same = cmp == Some(Ordering::Equal);
            let key = entry.key(parent);
            if !same {
                if key.to_lowercase().contains(&self.search)
                    && let Some(row) = entry.row(&dir, parent)
                {
                    self.data.push(row);
                }
                self.visited += 1;
                if self.visited >= SCAN || self.data.len() == PAGE {
                    self.next = Some(key);
                    break;
                }
            }
            if entry.folder {
                self.walk(&key, if same { &resume[1..] } else { &[] }, depth + 1)?;
                if self.next.is_some() {
                    break;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn page(root: &Path, values: &Value, parent: &str) -> Reply {
    page_for(Browser::Scripts, root, values, parent)
}
pub(super) fn page_for(browser: Browser, root: &Path, values: &Value, parent: &str) -> Reply {
    let after = param(values, "query", "after")?;
    let search = param(values, "query", "search")?.to_lowercase();
    let folders = match values.get("folders") {
        None => false,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => true,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => false,
        _ => {
            return Err(invalid(
                "query",
                "folders",
                "\"folders\" must be a boolean".into(),
            ));
        }
    };
    unknown(
        values,
        "query",
        &["path", "after", "search", "folders", "t"],
    )?;
    let mut page = Page {
        browser,
        root,
        search,
        folders,
        versions: vec![],
        data: vec![],
        next: None,
        visited: 0,
    };
    if page.search.is_empty() {
        page.list(parent, after)?;
    } else {
        let parts = if after.is_empty() {
            vec![]
        } else {
            after.split('/').collect()
        };
        page.walk("", &parts, 0)?;
    }
    Ok(PanelJson(
        json!({"code":200,"data":page.data,"next":page.next,"versions":page.versions}),
    ))
}

fn tree(
    browser: Browser,
    root: &Path,
    parent: &str,
    recurse: bool,
    en: bool,
    depth: usize,
) -> Result<Vec<Value>, Failure> {
    if depth > 256 {
        return Err(failure());
    }
    let path = relative(parent).ok_or_else(|| forbidden(en))?;
    if !parent.is_empty() && path.as_os_str().is_empty() {
        return Err(forbidden(en));
    }
    let dir = match Directory::open(root, &path) {
        Ok(dir) => dir,
        Err(err) if err.kind() == io::ErrorKind::NotFound && !recurse => return Ok(vec![]),
        Err(_) => return Err(forbidden(en)),
    };
    let mut items = entries(browser, &dir, false, true)?;
    items.sort_by(|a, b| {
        if recurse {
            b.folder
                .cmp(&a.folder)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| b.name.cmp(&a.name))
        } else {
            a.name.cmp(&b.name)
        }
    });
    let mut data = Vec::with_capacity(items.len());
    for entry in items {
        let Ok(meta) = fs::symlink_metadata(dir.path().join(&entry.name)) else {
            continue;
        };
        if meta.is_symlink() {
            continue;
        }
        let time = meta
            .created()
            .ok()
            .and_then(|v| v.duration_since(UNIX_EPOCH).ok())
            // Node builds the Date from a rounded floating point millisecond.
            .map_or(0, |d| {
                (d.as_secs() as f64 * 1000.0 + f64::from(d.subsec_nanos()) / 1e6).round() as u64
            });
        let key = entry.key(parent);
        if entry.folder {
            let children = if recurse {
                tree(browser, root, &key, true, en, depth + 1)?
            } else {
                vec![]
            };
            data.push(json!({"title":entry.name,"key":key,"type":"directory","parent":parent,"createTime":time,"children":children}));
        } else {
            data.push(json!({"title":entry.name,"type":"file","key":key,"parent":parent,"size":meta.len(),"createTime":time}));
        }
    }
    if matches!(browser, Browser::Logs) {
        // readDirs uses birth time for files, unlike the paged browser.
        // fs.readdir supplies filename order for equal timestamps.
        let first_file = data.partition_point(|row| row["type"] == "directory");
        data[first_file..].sort_by(|a, b| {
            b["createTime"]
                .as_u64()
                .cmp(&a["createTime"].as_u64())
                .then_with(|| a["title"].as_str().cmp(&b["title"].as_str()))
        });
    }
    Ok(data)
}

pub(super) fn legacy(root: &Path, parent: &str, en: bool) -> Reply {
    legacy_for(Browser::Scripts, root, parent, en)
}
pub(super) fn legacy_for(browser: Browser, root: &Path, parent: &str, en: bool) -> Reply {
    let rows = tree(browser, root, parent, parent.is_empty(), en, 0)?;
    Ok(PanelJson(json!({"code":200,"data":rows})))
}
