//! The manifest can contain 200,000 paths. Keep one entry and a bounded
//! SQLite page cache in memory. An empty filename opens a private temporary
//! database, deleted by SQLite even on error.
use super::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{
    Deserialize,
    de::{Error, MapAccess, Visitor},
};
use std::fmt;

#[derive(Deserialize, serde::Serialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Entry {
    File { mode: u32, sha256: String },
    Link { link: String },
}

pub(super) struct Inventory(Connection);

impl Inventory {
    pub(super) fn new() -> Result<Self> {
        let db = Connection::open("")?;
        db.execute_batch("PRAGMA cache_size=-768; PRAGMA temp_store=FILE;
            PRAGMA mmap_size=0; PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;
            CREATE TABLE files (name TEXT PRIMARY KEY, mode INTEGER NOT NULL, value TEXT NOT NULL) WITHOUT ROWID;
            BEGIN")?;
        Ok(Self(db))
    }

    pub(super) fn add(&self, key: &str, item: Entry) -> Result<()> {
        let (mode, value) = match item {
            Entry::File { mode, sha256 } => (i64::from(mode), sha256),
            Entry::Link { link } => (-1, link),
        };
        self.0
            .prepare_cached("INSERT INTO files VALUES (?1,?2,?3)")?
            .execute(params![key, mode, value])?;
        Ok(())
    }

    pub(super) fn remove(&self, key: &str) -> Result<Entry> {
        let found = self
            .0
            .prepare_cached("DELETE FROM files WHERE name=?1 RETURNING mode,value")?
            .query_row([key], |row| {
                let mode: i64 = row.get(0)?;
                let value = row.get(1)?;
                Ok(if mode < 0 {
                    Entry::Link { link: value }
                } else {
                    Entry::File {
                        mode: mode as u32,
                        sha256: value,
                    }
                })
            })
            .optional()?;
        found.ok_or_else(|| "extra bundle entry".into())
    }

    pub(super) fn create_links(&self, dir: &std::path::Path) -> Result<()> {
        let mut stmt = self
            .0
            .prepare("SELECT name,value FROM files WHERE mode=-1")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            let link: String = row.get(1)?;
            std::os::unix::fs::symlink(link, dir.join(name))?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn count(&self) -> Result<usize> {
        Ok(self
            .0
            .query_row("SELECT count(*) FROM files", [], |r| r.get(0))?)
    }
    pub(super) fn empty(&self) -> Result<bool> {
        Ok(self
            .0
            .query_row("SELECT NOT EXISTS(SELECT 1 FROM files)", [], |r| r.get(0))?)
    }

    pub(super) fn replace_dependencies(&self, other: &Self) -> Result<()> {
        if other.empty()? {
            return Err("empty dependency repair".into());
        }
        self.0.execute(
            "DELETE FROM files WHERE name GLOB 'source/node_modules/*'",
            [],
        )?;
        let mut stmt = other.0.prepare("SELECT name,mode,value FROM files")?;
        let mut rows = stmt.query([])?;
        let mut insert = self.0.prepare("INSERT INTO files VALUES (?1,?2,?3)")?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            if !key.starts_with("source/node_modules/") {
                return Err("invalid repaired dependency inventory".into());
            }
            insert.execute(params![
                key,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?
            ])?;
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for Inventory {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Files;
        impl<'de> Visitor<'de> for Files {
            type Value = Inventory;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object of bundle entries")
            }
            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> std::result::Result<Inventory, M::Error> {
                let files = Inventory::new().map_err(M::Error::custom)?;
                let mut n = 0;
                while let Some(key) = map.next_key::<String>()? {
                    n += 1;
                    if n > 200000
                        || key.len() > 4096
                        || !(key.starts_with("source/") || key.starts_with("static/"))
                    {
                        return Err(M::Error::custom("invalid bundle entry name or count"));
                    }
                    let entry = map.next_value::<Entry>()?;
                    files.add(&key, entry).map_err(M::Error::custom)?;
                }
                Ok(files)
            }
        }
        d.deserialize_map(Files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manifest_rejects_duplicates_and_repair_outside_dependencies() {
        let item = r#""source/x":{"type":"link","link":"y"}"#;
        assert!(serde_json::from_str::<Inventory>(&format!("{{{item},{item}}}")).is_err());
        let inv = Inventory::new().unwrap();
        let repair = serde_json::from_str::<Inventory>(&format!("{{{item}}}")).unwrap();
        assert!(inv.replace_dependencies(&repair).is_err());
        inv.add(
            "source/x",
            Entry::Link {
                link: "target".into(),
            },
        )
        .unwrap();
        assert!(!inv.empty().unwrap());
        assert!(matches!(inv.remove("source/x").unwrap(),Entry::Link{link} if link=="target"));
        assert!(inv.remove("source/x").is_err());
        assert!(inv.empty().unwrap());
    }
}

impl serde::Serialize for Inventory {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::{Error, SerializeMap};
        let mut map = serializer.serialize_map(None)?;
        let mut stmt = self
            .0
            .prepare("SELECT name,mode,value FROM files ORDER BY name")
            .map_err(S::Error::custom)?;
        let mut rows = stmt.query([]).map_err(S::Error::custom)?;
        while let Some(row) = rows.next().map_err(S::Error::custom)? {
            let name: String = row.get(0).map_err(S::Error::custom)?;
            let mode: i64 = row.get(1).map_err(S::Error::custom)?;
            let value = row.get(2).map_err(S::Error::custom)?;
            let item = if mode < 0 {
                Entry::Link { link: value }
            } else {
                Entry::File {
                    mode: mode as u32,
                    sha256: value,
                }
            };
            map.serialize_entry(&name, &item)?;
        }
        map.end()
    }
}
