//! Node logReader cursors cover raw bytes and file identity. A reader may
//! switch between listeners in the middle of a multibyte append.
use super::super::{Failure, Reply, failure, invalid, required};
use crate::PanelJson;
use ring::digest::{Context, SHA256};
use serde_json::{Value, json};
use std::fs::File;
use std::sync::Arc;
use std::{
    collections::VecDeque,
    os::unix::fs::{FileExt, MetadataExt},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};
const MAX: u64 = 1024 * 1024;
const WINDOW: u64 = 4 * MAX;
const PATTERN: &str = r"/^\d{1,16}\.[a-f0-9]{64}$/";
pub(super) struct Options<'a> {
    follow: bool,
    tail: bool,
    offset: Option<u64>,
    limit: u64,
    cursor: Option<(&'a str, u64, &'a str)>,
}
impl<'a> Options<'a> {
    pub(super) fn parse(v: &'a Value) -> Result<Self, Failure> {
        let bad = |k: &str, s: &str| invalid("query", k, format!("\"{k}\" {s}"));
        let flag = |k: &str| match v.get(k) {
            None => Ok(false),
            Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => Ok(true),
            Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => Ok(false),
            _ => Err(bad(k, "must be a boolean")),
        };
        let number = |k: &str, min: u64, max: u64| -> Result<Option<u64>, Failure> {
            let Some(val) = v.get(k) else { return Ok(None) };
            let n = val
                .as_str()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|n| n.is_finite())
                .ok_or_else(|| bad(k, "must be a number"))?;
            if n.fract() != 0. {
                return Err(bad(k, "must be an integer"));
            }
            if n < min as f64 {
                return Err(bad(k, &format!("must be greater than or equal to {min}")));
            }
            if n > 9007199254740991. {
                return Err(bad(k, "must be a safe number"));
            }
            if n > max as f64 {
                return Err(bad(k, &format!("must be less than or equal to {max}")));
            }
            Ok(Some(n as u64))
        };
        let follow = flag("follow")?;
        let cursor = if v.get("cursor").is_some() {
            let s = required(v, "query", "cursor")?;
            let Some((from, hash)) = s.split_once('.').filter(|(f, h)| {
                !f.is_empty()
                    && f.len() <= 16
                    && f.bytes().all(|b| b.is_ascii_digit())
                    && h.len() == 64
                    && h.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            }) else {
                return Err(bad(
                    "cursor",
                    &format!("with value \"{s}\" fails to match the required pattern: {PATTERN}"),
                ));
            };
            Some((s, from.parse().unwrap(), hash))
        } else {
            None
        };
        let offset = number("offset", 0, u64::MAX)?;
        let limit = number("limit", 1, MAX)?.unwrap_or(MAX / 4).max(4);
        let tail = flag("tail")?;
        if v.get("t").is_some() {
            required(v, "query", "t")?;
        }
        Ok(Self {
            follow,
            tail,
            offset,
            limit,
            cursor,
        })
    }
}

fn clean(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("\x1b[") {
        output.push_str(&rest[..i]);
        rest = &rest[i + 2..];
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        if n > 0 && rest.as_bytes().get(n) == Some(&b'm') {
            rest = &rest[n + 1..]
        } else {
            output.push_str("\x1b[")
        }
    }
    output.push_str(rest);
    output
}

fn complete(bytes: &[u8], limit: usize) -> (usize, usize) {
    let start = bytes.iter().take_while(|b| **b & 0xc0 == 0x80).count();
    let end = bytes.len().min(start + limit);
    if end == start {
        return (start, end);
    }
    let mut last = end - 1;
    while last > start && bytes[last] & 0xc0 == 0x80 {
        last -= 1
    }
    let size = match bytes[last] {
        0..=127 => 1,
        128..=223 => 2,
        224..=239 => 3,
        _ => 4,
    };
    (start, if last + size > end { last } else { end })
}

fn digest(m: &std::fs::Metadata, from: u64, bytes: &[u8]) -> String {
    let mut ctx = Context::new(&SHA256);
    ctx.update(format!("{}:{}:{from}:", m.dev(), m.ino()).as_bytes());
    ctx.update(bytes);
    data_encoding::HEXLOWER.encode(ctx.finish().as_ref())
}

#[derive(PartialEq)]
struct Version(u64, u64, u64, i64, i64, i64, i64, Option<SystemTime>);
fn version(m: &std::fs::Metadata) -> Version {
    Version(
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
        m.created().ok(),
    )
}
// Cache only validated EOF positions. Never retain log bytes or extend a
// deadline on a hit. A fresh timestamp may still be shared by a rewrite.
#[derive(Default, Clone)]
pub(super) struct Ends(Arc<Mutex<VecDeque<(Version, String, Instant)>>>);
pub(super) fn read(file: Option<File>, o: Options<'_>, running: bool, cache: &Ends) -> Reply {
    let mut body = json!({"code":200,"data":""});
    if running {
        body["logStatus"] = json!("running")
    }
    let Some(f) = file else {
        body.as_object_mut().unwrap().extend(
            json!({"offset":0,"nextOffset":0,"total":0,"truncated":false})
                .as_object()
                .unwrap()
                .clone(),
        );
        return Ok(PanelJson(body));
    };
    let m = f.metadata().map_err(|_| failure())?;
    let total = m.len();
    let mut start = match o.offset {
        Some(n) if !o.tail => total.min(n),
        _ => total.saturating_sub(o.limit),
    };
    let resume = o.cursor.filter(|_| !o.tail && o.offset.is_some());
    let now = Instant::now();
    let hit = resume.is_some_and(|(cursor, _, _)| {
        o.offset == Some(total)
            && cache.0.lock().unwrap().iter().any(|(v, c, at)| {
                c == cursor
                    && *v == version(&m)
                    && now.saturating_duration_since(*at) < Duration::from_secs(30)
            })
    });
    let mut from = resume.map_or(start, |(_, n, _)| n);
    let mut reset =
        resume.is_some() && (o.offset != Some(start) || from > start || start - from > WINDOW);
    if reset {
        from = 0;
        start = 0
    }
    let window = |pos: u64, end: u64| -> Result<Vec<u8>, Failure> {
        let mut bytes = vec![0; (end.min(total) - pos) as usize];
        let n = f.read_at(&mut bytes, pos).map_err(|_| failure())?;
        bytes.truncate(n);
        Ok(bytes)
    };
    let mut bytes = if hit {
        from = start;
        vec![]
    } else {
        window(from, start + o.limit + 3)?
    };
    if !hit
        && !reset
        && let Some((_, _, hash)) = resume
    {
        let len = (start - from) as usize;
        if bytes.len() < len || digest(&m, from, &bytes[..len]) != hash {
            reset = true;
            start = 0;
            from = 0;
            bytes = window(0, o.limit + 3)?;
        }
    }
    let tail = &bytes[(start - from) as usize..];
    let (left, right) = complete(tail, o.limit as usize);
    let offset = start + left as u64;
    let next = start + right as u64;
    let text = String::from_utf8_lossy(&tail[left..right]);
    body["data"] = if o.follow {
        json!(text)
    } else {
        json!(clean(&text))
    };
    if o.follow || o.cursor.is_some() {
        let keep = from.max(next.saturating_sub(WINDOW));
        let cursor = if !reset
            && next == start
            && let Some((s, _, _)) = resume
        {
            s.to_owned()
        } else {
            format!(
                "{keep}.{}",
                digest(
                    &m,
                    keep,
                    &bytes[(keep - from) as usize..(next - from) as usize]
                )
            )
        };
        body["cursor"] = json!(cursor);
        body["reset"] = json!(reset);
        let settled = |s: i64| {
            s > 0
                && SystemTime::UNIX_EPOCH
                    .elapsed()
                    .is_ok_and(|t| t.as_secs() >= s as u64 + 3)
        };
        if !hit
            && next == total
            && settled(m.mtime())
            && settled(m.ctime())
            && f.metadata().is_ok_and(|last| version(&last) == version(&m))
        {
            let mut entries = cache.0.lock().unwrap();
            if entries.len() >= 256 {
                entries.pop_front();
            }
            entries.push_back((version(&m), cursor, now));
        }
    }
    body["offset"] = json!(offset);
    body["nextOffset"] = json!(next);
    body["total"] = json!(total);
    body["truncated"] = json!(offset > 0 || next < total);
    Ok(PanelJson(body))
}

#[test]
fn log_boundaries() {
    assert_eq!(complete("青龙".as_bytes(), 4), (0, 3));
    assert_eq!(complete(&[0x80, 0x81, 65, 0xf0, 0x90], 4), (2, 3));
    assert_eq!(clean("\x1b[31mOK\x1b[0m\x1b[1;2m"), "OK\x1b[1;2m");
}
