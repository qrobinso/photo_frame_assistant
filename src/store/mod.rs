//! Storage for read-only inventory and isolated playback trials.
pub mod migration;
pub mod playback;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub struct VideoImpact {
    pub records: i64,
    pub entries: i64,
    pub video_only_playlists: i64,
    pub affected_frames: i64,
}

/// Count memberships separately from assets. A shared playlist can affect many
/// frames, and a single video can occur multiple times in a playlist.
pub fn video_impact(path: &Path) -> rusqlite::Result<VideoImpact> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    video_counts(&db)
}
pub fn video_counts(db: &Connection) -> rusqlite::Result<VideoImpact> {
    // One statement gives all counts the same snapshot. Old imports sometimes
    // only have a filename, so check both the stored media type and the suffix.
    db.query_row(
        "WITH video AS (
            SELECT id FROM photo
            WHERE lower(trim(media_type)) = 'video'
               OR lower(substr(filename, -4)) IN ('.mov', '.mp4')
         ), video_only AS (
            SELECT p.id FROM playlist p
            JOIN playlist_entry e ON e.playlist_id = p.id
            LEFT JOIN video v ON v.id = e.photo_id
            GROUP BY p.id HAVING count(*) = count(v.id)
         )
         SELECT (SELECT count(*) FROM video),
                (SELECT count(*) FROM playlist_entry WHERE photo_id IN video),
                (SELECT count(*) FROM video_only),
                (SELECT count(*) FROM photo_frame WHERE playlist_id IN video_only)",
        [],
        |row| {
            Ok(VideoImpact {
                records: row.get(0)?,
                entries: row.get(1)?,
                video_only_playlists: row.get(2)?,
                affected_frames: row.get(3)?,
            })
        },
    )
}
