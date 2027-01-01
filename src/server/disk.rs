//! A separate expendable manifest keeps cache churn out of the library WAL.
use super::cache::Format;
use crate::render::{Panel, RENDERER_VERSION, Settings};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
const BUDGET: i64 = 256 * 1024 * 1024;
pub struct Disk {
    root: PathBuf,
    index: Connection,
}
pub fn key(
    data: &[u8],
    format: Format,
    settings: &Settings,
    mask: Option<&image::GrayImage>,
) -> String {
    let mut h = Sha256::new();
    h.update(RENDERER_VERSION.to_be_bytes());
    h.update([u8::from(cfg!(feature = "tract-onnx"))]);
    match format {
        Format::Jpeg => h.update([0]),
        Format::Lcd(w, b) => {
            h.update([1]);
            h.update(w.to_be_bytes());
            h.update(b.to_be_bytes());
        }
        Format::Packed(p, landscape) => {
            h.update([if p == Panel::Seeed { 2 } else { 3 }, landscape as u8])
        }
    }
    h.update(Sha256::digest(data));
    if let Some(m) = mask {
        h.update(Sha256::digest(m.as_raw()));
    }
    h.update(serde_json::to_vec(settings).unwrap());
    format!("{:x}", h.finalize())
}
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
impl Disk {
    pub fn open(db: &Path) -> Result<Self> {
        let root = std::env::var_os("PFA_CACHE_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| db.with_file_name("render-cache"));
        fs::create_dir_all(&root)?;
        let index = Connection::open(root.join("manifest.db"))?;
        index.busy_timeout(Duration::from_millis(50))?;
        index.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
 CREATE TABLE IF NOT EXISTS cache(key TEXT PRIMARY KEY,bytes INTEGER,digest BLOB,used INTEGER);
 CREATE INDEX IF NOT EXISTS access ON cache(used)",
        )?;
        Ok(Self { root, index })
    }
    fn file(&self, key: &str) -> PathBuf {
        self.root.join(format!("{key}.bin"))
    }
    pub fn load(&self, key: &str) -> Option<Vec<u8>> {
        let (size, digest, used): (i64, Vec<u8>, i64) = self
            .index
            .query_row(
                "SELECT bytes,digest,used FROM cache WHERE key=?",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok()?;
        let path = self.file(key);
        let info = fs::symlink_metadata(&path).ok()?;
        if size > 32 * 1024 * 1024 || !info.is_file() || info.len() != size as u64 {
            return None;
        }
        let data = fs::read(path).ok()?;
        if Sha256::digest(&data)[..] != digest {
            return None;
        }
        if super::now_ms() / 1000 - used > 300 {
            let _ = self
                .index
                .execute("UPDATE cache SET used=unixepoch() WHERE key=?", [key]);
        }
        Some(data)
    }
    pub fn save(&self, key: &str, bytes: &[u8]) -> Result<()> {
        if bytes.len() > 32 * 1024 * 1024 || fs2::available_space(&self.root)? < 64 * 1024 * 1024 {
            return Ok(());
        }
        let mut temp = tempfile::NamedTempFile::new_in(&self.root)?;
        temp.write_all(bytes)?;
        let tx = self.index.unchecked_transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO cache VALUES(?,?,?,unixepoch())",
            params![key, bytes.len() as i64, Sha256::digest(bytes).as_slice()],
        )?;
        temp.persist(self.file(key))?;
        let mut total: i64 = tx.query_row("SELECT sum(bytes) FROM cache", [], |r| r.get(0))?;
        if total > BUDGET * 9 / 10 {
            let mut stmt =
                tx.prepare("SELECT key,bytes FROM cache WHERE key!=? ORDER BY used ASC")?;
            let expired = stmt
                .query_map([key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (k, n) in expired {
                if total <= BUDGET * 3 / 4 {
                    break;
                }
                if k.len() == 64 && k.bytes().all(|v| v.is_ascii_hexdigit()) {
                    let _ = fs::remove_file(self.file(&k));
                }
                tx.execute("DELETE FROM cache WHERE key=?", [k])?;
                total -= n;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
#[test]
fn corrupt_cache_never_serves_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("pfa.db");
    let disk = Disk::open(&db).unwrap();
    let k = key(b"orig", Format::Jpeg, &Settings::default(), None);
    disk.save(&k, b"first").unwrap();
    assert_eq!(disk.load(&k).unwrap(), b"first");
    fs::write(disk.file(&k), b"other").unwrap();
    assert!(disk.load(&k).is_none());
}
