//! Read only the matching record from the same ip2region files as develop.
//! No remote lookup and no per-request copy of either database.
use std::{fs::File, net::IpAddr, os::unix::fs::FileExt, path::PathBuf};

pub(super) fn lookup(ip: &str) -> String {
    ip.parse().ok().and_then(resolve).unwrap_or_default()
}

fn resolve(ip: IpAddr) -> Option<String> {
    match ip {
        IpAddr::V4(v) => ipv4(v.into()),
        IpAddr::V6(v) if v.is_loopback() => Some("本机地址".into()),
        IpAddr::V6(v) => {
            let n = u128::from(v);
            let net = (n >> 64) as u64;
            if net == 0 {
                return ipv4(n as u32);
            }
            if net >> 48 == 0x2002 {
                return ipv4((net >> 16) as u32);
            }
            if net >> 32 == 0x20010000 {
                return ipv4(!n as u32);
            }
            if n >> 32 & 0xffff == 0x5efe {
                return ipv4(n as u32);
            }
            ipv6(net)
        }
    }
}

fn data(name: &str) -> Option<File> {
    let dir = std::env::var_os("QL_IP_REGION_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("QL_DIR").unwrap_or_else(|| "/ql".into()))
                .join("node_modules/ip2region/data")
        });
    File::open(dir.join(name)).ok()
}

fn integer(file: &File, offset: u64, width: usize) -> Option<u64> {
    let mut buf = [0; 8];
    file.read_exact_at(buf.get_mut(..width)?, offset).ok()?;
    Some(u64::from_le_bytes(buf))
}

fn join(fields: [&str; 4]) -> String {
    let mut out = vec![];
    for s in fields {
        if !s.is_empty() && s != "0" && !out.contains(&s) {
            out.push(s);
        }
    }
    out.join(" ")
}

fn ipv4(ip: u32) -> Option<String> {
    let db = data("ip2region.db")?;
    let first = integer(&db, 0, 4)?;
    let mut right = integer(&db, 4, 4)?.checked_sub(first)? / 12 + 1;
    let mut left = 0;
    while left < right {
        let mid = (left + right) / 2;
        let pos = first + mid * 12;
        if u64::from(ip) < integer(&db, pos, 4)? {
            right = mid;
            continue;
        }
        if u64::from(ip) > integer(&db, pos + 4, 4)? {
            left = mid + 1;
            continue;
        }
        let meta = integer(&db, pos + 8, 4)?;
        let mut row = vec![0; (meta >> 24) as usize];
        db.read_exact_at(&mut row, meta & 0xffffff).ok()?;
        let parts: Vec<_> = std::str::from_utf8(row.get(4..)?)
            .ok()?
            .split('|')
            .collect();
        return Some(join([
            parts.first()?,
            parts.get(2)?,
            parts.get(3)?,
            parts.get(4)?,
        ]));
    }
    None
}

fn field(db: &File, mut pos: u64, width: usize) -> Option<String> {
    for _ in 0..8 {
        if matches!(integer(db, pos, 1)?, 1 | 2) {
            pos = integer(db, pos + 1, width)?;
            continue;
        }
        let mut bytes = [0; 1024];
        let len = db.read_at(&mut bytes, pos).ok()?;
        let end = bytes[..len].iter().position(|&c| c == 0)?;
        return String::from_utf8(bytes[..end].to_vec()).ok();
    }
    None
}

fn ipv6(net: u64) -> Option<String> {
    let db = data("ipv6wry.db")?;
    if integer(&db, 0, 4)? != u32::from_le_bytes(*b"IPDB") as u64 {
        return None;
    }
    let width = integer(&db, 6, 1)? as usize;
    let mut count = integer(&db, 8, 8)?;
    let base = integer(&db, 16, 8)?;
    let stride = 8 + width as u64;
    if !(1..=6).contains(&width)
        || base.checked_add(count.checked_mul(stride)?)? > db.metadata().ok()?.len()
    {
        return None;
    }
    let mut start = 0;
    while start + 1 < count {
        let mid = (start + count) / 2;
        if net < integer(&db, base + mid * stride, 8)? {
            count = mid;
        } else {
            start = mid;
        }
    }
    let mut pos = integer(&db, base + start * stride + 8, width)?;
    for _ in 0..8 {
        let flag = integer(&db, pos, 1)?;
        if flag == 1 {
            pos = integer(&db, pos + 1, width)?;
            continue;
        }
        let area = field(&db, pos, width)?;
        let isp = field(
            &db,
            pos + 1 + if flag == 2 { width } else { area.len() } as u64,
            width,
        )?;
        return Some(locality(&area, &isp));
    }
    None
}

fn locality(area: &str, isp: &str) -> String {
    let area = area.split_whitespace().collect::<String>();
    let (country, rest) = if area.chars().position(|c| c == '国') == Some(1) {
        area.split_at(area.find('国').unwrap() + '国'.len_utf8())
    } else {
        ("", area.as_str())
    };
    let Some(end) = [
        "省",
        "北京市",
        "天津市",
        "上海市",
        "重庆市",
        "内蒙古",
        "广西",
        "西藏",
        "宁夏",
        "新疆",
    ]
    .iter()
    .find_map(|p| rest.find(p).map(|pos| pos + p.len())) else {
        return join([country, "", "", isp]);
    };
    let (province, tail) = rest.split_at(end);
    let city = if province.ends_with('市') {
        ""
    } else {
        tail.find(['市', '州'])
            .map(|i| {
                &tail[..i + if tail[i..].starts_with("州市") {
                    "州市".len()
                } else {
                    "市".len()
                }]
            })
            .unwrap_or("")
    };
    join([country, province, city, isp])
}

#[test]
fn region_format() {
    assert_eq!(lookup("::1"), "本机地址");
    assert_eq!(
        locality("中国广东省广州市", "电信"),
        "中国 广东省 广州市 电信"
    );
    assert_eq!(locality("中国北京市", "联通"), "中国 北京市 联通");
    assert_eq!(join(["", "", "内网IP", "内网IP"]), "内网IP");
}
