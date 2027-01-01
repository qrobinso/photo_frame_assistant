//! Ordered playback on a private copy of a 0.5 library.
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, TransactionBehavior, backup::Backup, params,
};
use std::{error::Error, path::Path, time::Duration};

const SCHEMA: &str = "
CREATE TABLE pfa_trial(version INTEGER NOT NULL);
INSERT INTO pfa_trial VALUES(1);
CREATE INDEX pfa_order ON playlist_entry(playlist_id, \"order\", id);
CREATE TABLE pfa_playback(
    frame_id TEXT PRIMARY KEY REFERENCES photo_frame(id),
    playlist_id INTEGER NOT NULL,
    entry_id INTEGER NOT NULL,
    offered_ms INTEGER NOT NULL
);";

/// Copy with SQLite's backup API, including committed WAL pages. Never open
/// the source for writes or replace an existing destination.
pub fn prepare(snapshot: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let source = Connection::open_with_flags(snapshot, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let temp = tempfile::NamedTempFile::new_in(output.parent().unwrap_or(Path::new(".")))?;
    {
        let mut db = Connection::open(temp.path())?;
        Backup::new(&source, &mut db)?.run_to_completion(128, Duration::from_millis(1), None)?;
        db.execute_batch("PRAGMA journal_mode=DELETE;")?;
        db.execute_batch(SCHEMA)?;
        db.prepare(FRAME)?;
        db.prepare(SELECT)?;
        db.prepare(UPDATE)?;
        db.prepare(EVENT)?;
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
    Ok(db)
}

#[derive(Default)]
pub struct Frame {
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
    FROM playlist_entry e JOIN photo p ON p.id=e.photo_id
    WHERE e.playlist_id=?1 AND (e.\"order\",e.id)>=(?2,?3)
    AND (e.id IS NOT ?5)
    AND lower(trim(coalesce(p.media_type,'photo'))) != 'video'
    AND lower(substr(p.filename,-4)) NOT IN ('.mp4','.mov')
    ORDER BY e.\"order\",e.id LIMIT 1";

impl Frame {
    pub fn select(&self, db: &Connection, now: i64) -> rusqlite::Result<Option<Selection>> {
        let Some(playlist) = self.playlist else {
            return Ok(None);
        };
        let retry = self
            .last_offer
            .is_some_and(|ms| (0..15_000).contains(&now.saturating_sub(ms)));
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
        tx.execute(UPDATE, params![selection.photo, ms, id])?;
        tx.execute(EVENT, params![id, ms, selection.photo])?;
    }
    tx.commit()?;
    Ok(true)
}
