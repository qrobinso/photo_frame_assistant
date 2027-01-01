//! Ordered playback on a private copy of a 0.5 library.
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, TransactionBehavior, backup::Backup, params,
};
use std::{error::Error, path::Path, time::Duration};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS pfa_trial(version INTEGER NOT NULL);
INSERT INTO pfa_trial SELECT 1 WHERE NOT EXISTS(SELECT 1 FROM pfa_trial);
CREATE INDEX IF NOT EXISTS pfa_order ON playlist_entry(playlist_id, \"order\", id);
CREATE TABLE IF NOT EXISTS pfa_playback(
    frame_id TEXT PRIMARY KEY REFERENCES photo_frame(id),
    playlist_id INTEGER NOT NULL,
    entry_id INTEGER NOT NULL,
    offered_ms INTEGER NOT NULL
);";

const STATE: &str = "CREATE TABLE IF NOT EXISTS pfa_files(filename TEXT PRIMARY KEY,bytes INTEGER,digest BLOB,retired INTEGER);
    CREATE TABLE IF NOT EXISTS pfa_edits(photo_id INTEGER REFERENCES photo(id) ON DELETE CASCADE,revision INTEGER,transform TEXT,PRIMARY KEY(photo_id,revision));
    CREATE TABLE IF NOT EXISTS pfa_profiles(frame_id TEXT REFERENCES photo_frame(id) ON DELETE CASCADE,revision INTEGER,config TEXT NOT NULL,PRIMARY KEY(frame_id,revision));
    CREATE TABLE IF NOT EXISTS pfa_originals(photo_id INTEGER PRIMARY KEY REFERENCES photo(id) ON DELETE CASCADE,filename TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS pfa_format(frame_id TEXT PRIMARY KEY REFERENCES photo_frame(id) ON DELETE CASCADE,kind TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS pfa_wake(frame_id TEXT PRIMARY KEY REFERENCES photo_frame(id) ON DELETE CASCADE,drift REAL NOT NULL);
    CREATE TABLE IF NOT EXISTS pfa_settings(frame_id TEXT PRIMARY KEY REFERENCES photo_frame(id) ON DELETE CASCADE, config TEXT NOT NULL DEFAULT '{}',revision INTEGER NOT NULL DEFAULT 0,counter INTEGER NOT NULL DEFAULT 0,pending INTEGER);
    CREATE TABLE IF NOT EXISTS pfa_shuffle(frame_id TEXT REFERENCES photo_frame(id) ON DELETE CASCADE,entry_id INTEGER,position INTEGER,PRIMARY KEY(frame_id,position));
    CREATE TABLE IF NOT EXISTS pfa_history(id INTEGER PRIMARY KEY,frame_id TEXT REFERENCES photo_frame(id) ON DELETE CASCADE,entry_id INTEGER);
    CREATE INDEX IF NOT EXISTS pfa_history_frame ON pfa_history(frame_id,id);
    CREATE VIEW IF NOT EXISTS pfa_stills AS SELECT * FROM photo WHERE lower(trim(coalesce(media_type,'photo')))!='video' AND lower(substr(filename,-4)) NOT IN ('.mov','.mp4');
    CREATE TABLE IF NOT EXISTS pfa_unreadable(photo_id INTEGER PRIMARY KEY REFERENCES photo(id) ON DELETE CASCADE,filename TEXT,stamp TEXT,failures INTEGER,failed_at INTEGER);
    CREATE VIEW IF NOT EXISTS pfa_playable AS SELECT * FROM pfa_stills WHERE id NOT IN
        (SELECT photo_id FROM pfa_unreadable WHERE failures>=3 AND failed_at>unixepoch()-86400);";

/// Copy with SQLite's backup API, including committed WAL pages. Never open
/// the source for writes or replace an existing destination.
pub fn prepare(snapshot: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let source = Connection::open_with_flags(snapshot, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let temp = tempfile::NamedTempFile::new_in(output.parent().unwrap_or(Path::new(".")))?;
    {
        let mut db = Connection::open(temp.path())?;
        Backup::new(&source, &mut db)?.run_to_completion(128, Duration::from_millis(1), None)?;
        db.execute_batch("PRAGMA journal_mode=DELETE;")?;
        super::migration::validate_copy(&db)?;
        db.execute_batch(SCHEMA)?;
        {
            // Serving adds these tables. Check the queries, then roll back.
            let trial = db.unchecked_transaction()?;
            trial.execute_batch(STATE)?;
            for sql in [FRAME, SELECT, UPDATE, EVENT] {
                trial.prepare(sql)?;
            }
        }
        let check: String = db.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
        if check != "ok" {
            return Err("SQLite integrity check failed".into());
        }
    }
    temp.persist_noclobber(output)?;
    Ok(())
}

pub fn open_trial(path: &Path) -> Result<Connection, Box<dyn Error>> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let version: i64 = db.query_row("SELECT version FROM pfa_trial", [], |r| r.get(0))?;
    if version != 1 {
        return Err("unrecognized trial schema".into());
    }
    db.busy_timeout(Duration::from_millis(250))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")?;
    db.execute_batch(STATE)?;
    Ok(db)
}

fn stamp(uploads: &Path, file: &str) -> String {
    std::fs::symlink_metadata(uploads.join(file))
        .and_then(|m| Ok(format!("{}:{:?}", m.len(), m.modified()?)))
        .unwrap_or_else(|_| "missing".into())
}

/// Count a failed render. After three for one version of the file, playback
/// skips the photo and retries it once a day. Returns true when that starts.
pub fn failed(db: &Connection, uploads: &Path, photo: i64, file: &str) -> rusqlite::Result<bool> {
    let failures: i64 = db.query_row(
        "INSERT INTO pfa_unreadable VALUES(?1,?2,?3,1,unixepoch())
        ON CONFLICT(photo_id) DO UPDATE SET failures=failures+1,failed_at=excluded.failed_at,
        filename=excluded.filename,stamp=excluded.stamp RETURNING failures",
        params![photo, file, stamp(uploads, file)],
        |r| r.get(0),
    )?;
    Ok(failures == 3)
}

/// Forget failures of files that were since repaired, replaced or restored.
pub fn forgive_changed(db: &Connection, uploads: &Path) -> rusqlite::Result<()> {
    let rows = db
        .prepare_cached("SELECT photo_id,filename,stamp FROM pfa_unreadable")?
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (photo, file, old) in rows {
        if stamp(uploads, &file) != old {
            db.execute("DELETE FROM pfa_unreadable WHERE photo_id=?1", [photo])?;
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct Frame {
    pub id: String,
    pub landscape: bool,
    pub resolution: Option<String>,
    pub capabilities: Option<String>,
    pub shuffle: bool,
    pub playlist: Option<i64>,
    anchor: Option<(i64, i64)>,
    last_offer: Option<i64>,
}

const FRAME: &str = "SELECT f.orientation, f.screen_resolution, f.capabilities,
    f.shuffle_enabled, f.playlist_id, e.\"order\", e.id, c.offered_ms
    FROM photo_frame f LEFT JOIN pfa_playback c
    ON c.frame_id=f.id AND c.playlist_id=f.playlist_id
    LEFT JOIN playlist_entry e ON e.id=c.entry_id AND e.playlist_id=f.playlist_id
    WHERE f.id=?1";

pub fn frame(db: &Connection, id: &str) -> rusqlite::Result<Frame> {
    Ok(db
        .query_row(FRAME, [id], |r| {
            Ok(Frame {
                id: id.to_owned(),
                landscape: r.get::<_, Option<String>>(0)?.as_deref() == Some("landscape"),
                resolution: r.get(1)?,
                capabilities: r.get(2)?,
                shuffle: r.get::<_, Option<bool>>(3)?.unwrap_or(false),
                playlist: r.get(4)?,
                anchor: r.get::<_, Option<i64>>(5)?.zip(r.get(6)?),
                last_offer: r.get(7)?,
            })
        })
        .optional()?
        .unwrap_or_default())
}

pub struct Selection {
    pub entry: i64,
    pub photo: i64,
    pub filename: String,
    pub variant: Option<String>,
    pub replay: bool,
}

// The index seeks directly to the anchor. At most one wrap to the head.
// Distinct membership IDs preserve intentional repeats of one photo.
const SELECT: &str = "SELECT e.id,p.id,p.filename,
    CASE WHEN ?4 THEN p.landscape_version ELSE p.portrait_version END
    FROM playlist_entry e JOIN pfa_playable p ON p.id=e.photo_id
    WHERE e.playlist_id=?1 AND (e.\"order\",e.id)>=(?2,?3)
    AND (e.id IS NOT ?5)
    ORDER BY e.\"order\",e.id LIMIT 1";

impl Frame {
    pub fn has_photos(&self, db: &Connection) -> rusqlite::Result<bool> {
        db.prepare_cached("SELECT 1 FROM playlist_entry e JOIN pfa_stills p ON p.id=e.photo_id WHERE e.playlist_id=?1 LIMIT 1")?
            .exists([self.playlist])
    }
    pub fn select(&self, db: &Connection, now: i64) -> rusqlite::Result<Option<Selection>> {
        let Some(playlist) = self.playlist else {
            return Ok(None);
        };
        let retry = self
            .last_offer
            .is_some_and(|ms| (0..15_000).contains(&now.saturating_sub(ms)));
        let pending = db
            .query_row(
                "SELECT pending FROM pfa_settings WHERE frame_id=?1",
                [&self.id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten();
        let by_id = |entry: i64, replay: bool| {
            db.query_row("SELECT p.id,p.filename,CASE WHEN ?3 THEN p.landscape_version ELSE p.portrait_version END
            FROM playlist_entry e JOIN pfa_playable p ON p.id=e.photo_id WHERE e.playlist_id=?1 AND e.id=?2",params![playlist,entry,self.landscape],|r|Ok(Selection{entry,photo:r.get(0)?,filename:r.get(1)?,variant:r.get(2)?,replay})).optional()
        };
        if let Some(entry) = pending
            && let Some(target) = by_id(entry, false)?
        {
            return Ok(Some(target));
        }
        if self.shuffle {
            if retry
                && let Some((_, entry)) = self.anchor
                && let Some(current) = by_id(entry, true)?
            {
                return Ok(Some(current));
            }
            let first = || {
                db.query_row("SELECT s.entry_id FROM pfa_shuffle s JOIN playlist_entry e ON e.id=s.entry_id JOIN pfa_playable p ON p.id=e.photo_id WHERE s.frame_id=?1 AND e.playlist_id=?2 ORDER BY s.position LIMIT 1",params![self.id,playlist],|r|r.get::<_,i64>(0)).optional()
            };
            if first()?.is_none() {
                use rand::seq::SliceRandom;
                let mut ids=db.prepare("SELECT e.id,p.id FROM playlist_entry e JOIN pfa_playable p ON p.id=e.photo_id WHERE e.playlist_id=?1 ORDER BY e.id")?.query_map([playlist],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?)))?.collect::<Result<Vec<_>,_>>()?;
                if ids.is_empty() {
                    return Ok(None);
                }
                ids.shuffle(&mut rand::rng());
                if let Some((_, old)) = self.anchor
                    && let Some(&(_, previous)) = ids.iter().find(|x| x.0 == old)
                    && ids[0].1 == previous
                    && let Some(index) = ids.iter().position(|x| x.1 != previous)
                {
                    ids.swap(0, index);
                }
                let savepoint = db
                    .is_autocommit()
                    .then(|| db.unchecked_transaction())
                    .transpose()?;
                db.execute("DELETE FROM pfa_shuffle WHERE frame_id=?1", [&self.id])?;
                {
                    let mut stmt = db.prepare("INSERT INTO pfa_shuffle VALUES(?1,?2,?3)")?;
                    for (pos, (entry, _)) in ids.iter().enumerate() {
                        stmt.execute(params![self.id, entry, pos as i64])?;
                    }
                }
                if let Some(tx) = savepoint {
                    tx.commit()?;
                }
            }
            return match first()? {
                Some(entry) => by_id(entry, false),
                None => Ok(None),
            };
        }
        let mut query = db.prepare_cached(SELECT)?;
        let mut seek = |anchor: Option<(i64, i64)>| {
            let (order, id) = anchor.unwrap_or((i64::MIN, i64::MIN));
            let skip = anchor.filter(|_| !retry).map(|(_, entry)| entry);
            query
                .query_row(params![playlist, order, id, self.landscape, skip], |row| {
                    let entry = row.get(0)?;
                    Ok(Selection {
                        entry,
                        photo: row.get(1)?,
                        filename: row.get(2)?,
                        variant: row.get(3)?,
                        replay: retry && anchor.is_some_and(|(_, old)| old == entry),
                    })
                })
                .optional()
        };
        let next = seek(self.anchor)?;
        if next.is_none() && self.anchor.is_some() {
            seek(None)
        } else {
            Ok(next)
        }
    }
}

const UPDATE: &str = "UPDATE photo_frame SET current_photo_id=?1,
    last_wake_time=datetime(?2/1000,'unixepoch'),
    next_wake_time=CASE WHEN last_wake_time >= datetime(?2/1000-15,'unixepoch')
        AND next_wake_time>datetime(?2/1000,'unixepoch') THEN next_wake_time
        ELSE datetime(?2/1000+60*max(1,coalesce(sleep_interval,5)),'unixepoch') END
    WHERE id=?3";
const EVENT: &str = "INSERT INTO event_log(frame_id,event_type,source,timestamp,details)
    VALUES(?1,'photo_request','frame',datetime(?2/1000,'unixepoch'),json_object('photo_id',?3))";

pub fn data_version(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("PRAGMA data_version", [], |r| r.get(0))
}

/// The worker owns the sole writer. Reject a decision if an external
/// connection changed the trial database during selection or rendering.
pub fn offer(
    db: &mut Connection,
    version: i64,
    id: &str,
    playlist: i64,
    selection: &Selection,
    ms: i64,
) -> rusqlite::Result<bool> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if data_version(&tx)? != version {
        return Ok(false);
    }
    if !selection.replay {
        tx.execute("INSERT INTO pfa_playback(frame_id,playlist_id,entry_id,offered_ms)
            VALUES(?1,?2,?3,?4) ON CONFLICT(frame_id) DO UPDATE SET
            playlist_id=excluded.playlist_id,entry_id=excluded.entry_id,offered_ms=excluded.offered_ms",
            params![id,playlist,selection.entry,ms])?;
        tx.execute(
            "DELETE FROM pfa_shuffle WHERE frame_id=?1 AND entry_id=?2",
            params![id, selection.entry],
        )?;
        tx.execute(
            "UPDATE pfa_settings SET pending=NULL WHERE frame_id=?1 AND pending IS NOT NULL",
            [id],
        )?;
        tx.execute(
            "INSERT INTO pfa_history(frame_id,entry_id) VALUES(?1,?2)",
            params![id, selection.entry],
        )?;
        tx.execute("DELETE FROM pfa_history WHERE frame_id=?1 AND id <= (SELECT id FROM pfa_history WHERE frame_id=?1 ORDER BY id DESC LIMIT 1 OFFSET 32)",[id])?;
        tx.execute(UPDATE, params![selection.photo, ms, id])?;
        tx.execute(
            "DELETE FROM pfa_unreadable WHERE photo_id=?1",
            [selection.photo],
        )?;
        tx.execute(EVENT, params![id, ms, selection.photo])?;
    }
    tx.commit()?;
    Ok(true)
}

pub fn init(output: &Path) -> Result<(), Box<dyn Error>> {
    let temp = tempfile::NamedTempFile::new_in(output.parent().unwrap_or(Path::new(".")))?;
    {
        let db = Connection::open(temp.path())?;
        db.execute_batch(include_str!("schema.sql"))?;
        super::migration::validate_copy(&db)?;
        db.execute_batch(SCHEMA)?;
    }
    temp.persist_noclobber(output)?;
    Ok(())
}
