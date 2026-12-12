//! The note store: one SQLite file. Every save goes straight to disk (WAL, fully synced),
//! which is what lets the app have no save button: whatever the page last sent is what comes
//! back next launch.

use rusqlite::functions::FunctionFlags;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const SCHEMA_VERSION: i64 = 1;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Trashed notes older than this are purged at startup.
const TRASH_KEEP_MS: i64 = 30 * DAY_MS;
pub const BACKUPS_KEPT: usize = 7;
const TITLE_MAX: usize = 80;
const SEARCH_MAX: usize = 200;
const SNIPPET_LEN: usize = 60;

pub type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Folder {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub sort: f64,
    pub collapsed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NoteMeta {
    pub id: i64,
    pub folder_id: Option<i64>,
    pub title: String,
    pub created: i64,
    pub updated: i64,
    pub pinned: bool,
    pub trashed: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NoteBody {
    pub id: i64,
    pub body: String,
    pub sel_start: i64,
    pub sel_end: i64,
    pub scroll: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchHit {
    pub note_id: i64,
    pub snippet: String,
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// (year, month, day, hour, minute, second) in UTC for unix milliseconds. Howard Hinnant's
/// days-to-civil: enough for backup names and log lines without a date crate.
pub fn civil(ms: i64) -> (i64, u32, u32, u32, u32, u32) {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, (rem / 3600) as u32, (rem / 60 % 60) as u32, (rem % 60) as u32)
}

/// What the sidebar calls a note: its first line that still has text once markdown heading
/// marks are stripped, cut to 80 characters. Empty means the UI shows "Untitled".
pub fn derive_title(body: &str) -> String {
    body.lines()
        .map(|l| l.trim().trim_start_matches(|c: char| c == '#' || c.is_whitespace()))
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(TITLE_MAX).collect::<String>().trim_end().to_string())
        .unwrap_or_default()
}

/// Escapes LIKE's wildcards so a search for "100%" or "a_b" means those characters.
pub fn like_escape(q: &str) -> String {
    let mut s = String::with_capacity(q.len() + 2);
    for c in q.chars() {
        if matches!(c, '%' | '_' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s
}

/// Lowercases char by char (one char in, one out), so positions line up with the original.
/// SQLite's own LIKE only folds ASCII: search goes through this instead, as `sn_fold`.
pub fn fold(s: &str) -> String {
    s.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

/// What the page's append capture writes: a blank line between the note and the new text.
pub fn append_text(body: &str, text: &str) -> String {
    let sep = match body {
        "" => "",
        b if b.ends_with('\n') => "\n",
        _ => "\n\n",
    };
    format!("{body}{sep}{text}")
}

/// One line of `body` around the first case-insensitive match of `query`, about 60 chars,
/// with "…" where it was cut. Chars, not bytes, so it never splits a UTF-8 sequence.
pub fn snippet(body: &str, query: &str) -> String {
    let folded = |s: &str| -> Vec<char> { fold(s).chars().collect() };
    let q = folded(query);
    for line in body.lines() {
        let chars: Vec<char> = line.chars().collect();
        let low = folded(line);
        let Some(at) = (!q.is_empty() && q.len() <= low.len())
            .then(|| low.windows(q.len()).position(|w| w == q.as_slice()))
            .flatten()
        else {
            continue;
        };
        let lead = (SNIPPET_LEN.saturating_sub(q.len()) / 3).min(at);
        let mut start = at - lead;
        let end = (start + SNIPPET_LEN.max(q.len())).min(chars.len());
        // a short tail: pull the start back so the window stays ~60 chars
        start = start.min(end.saturating_sub(SNIPPET_LEN.max(q.len())));
        let mut s: String = chars[start..end].iter().collect::<String>();
        if start > 0 {
            s.insert(0, '…');
        }
        if end < chars.len() {
            s.push('…');
        }
        return s;
    }
    // matched across a line break (or only in the title): show the start of the note
    let first = body.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut s: String = first.chars().take(SNIPPET_LEN).collect();
    if first.chars().count() > SNIPPET_LEN {
        s.push('…');
    }
    s
}

fn folder_row(r: &Row) -> rusqlite::Result<Folder> {
    Ok(Folder { id: r.get(0)?, parent_id: r.get(1)?, name: r.get(2)?, sort: r.get(3)?, collapsed: r.get(4)? })
}

fn meta_row(r: &Row) -> rusqlite::Result<NoteMeta> {
    Ok(NoteMeta {
        id: r.get(0)?,
        folder_id: r.get(1)?,
        title: r.get(2)?,
        created: r.get(3)?,
        updated: r.get(4)?,
        pinned: r.get(5)?,
        trashed: r.get(6)?,
    })
}

const FOLDER_COLS: &str = "id, parent_id, name, sort, collapsed";
const META_COLS: &str = "id, folder_id, title, created, updated, pinned, trashed";

fn err(e: rusqlite::Error) -> String {
    e.to_string()
}

fn clean_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() {
        return Err("Folder name can't be empty".into());
    }
    Ok(n.chars().take(200).collect())
}

pub struct Db {
    conn: Connection,
}

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        Self::setup(Connection::open(path).map_err(err)?)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Db> {
        Self::setup(Connection::open_in_memory().map_err(err)?)
    }

    fn setup(conn: Connection) -> Result<Db> {
        // a second instance or a backup can hold the lock briefly: wait instead of failing a save
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(err)?;
        // FULL, not NORMAL: in WAL mode NORMAL leaves commits unsynced until a checkpoint, so a
        // power cut or BSOD could take minutes of typing with it. One fsync per debounced save is cheap.
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;")
            .map_err(err)?;
        conn.create_scalar_function("sn_fold", 1, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, |ctx| {
            Ok(fold(&ctx.get::<String>(0)?))
        })
        .map_err(err)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(err)?;
        if version > SCHEMA_VERSION {
            return Err(format!(
                "notes.db is from a newer Sublime Notes (schema {version}, this build knows {SCHEMA_VERSION})"
            ));
        }
        if version < 1 {
            conn.execute_batch(
                "BEGIN;
                CREATE TABLE folders(id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES folders(id),
                    name TEXT NOT NULL, sort REAL NOT NULL DEFAULT 0, collapsed INTEGER NOT NULL DEFAULT 0);
                CREATE TABLE notes(id INTEGER PRIMARY KEY, folder_id INTEGER REFERENCES folders(id),
                    title TEXT NOT NULL DEFAULT '', body TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL,
                    updated INTEGER NOT NULL, pinned INTEGER NOT NULL DEFAULT 0, trashed INTEGER,
                    sel_start INTEGER NOT NULL DEFAULT 0, sel_end INTEGER NOT NULL DEFAULT 0,
                    scroll REAL NOT NULL DEFAULT 0);
                CREATE TABLE state(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                CREATE INDEX notes_folder ON notes(folder_id);
                CREATE INDEX folders_parent ON folders(parent_id);
                PRAGMA user_version = 1;
                COMMIT;",
            )
            .map_err(err)?;
        }
        Ok(Db { conn })
    }

    // ---- reads ----

    pub fn folders(&self) -> Result<Vec<Folder>> {
        let mut st = self.conn.prepare(&format!("SELECT {FOLDER_COLS} FROM folders ORDER BY id")).map_err(err)?;
        let rows = st.query_map([], folder_row).map_err(err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(err)
    }

    /// Every note's metadata, trashed ones included (the page shows those under Trash).
    pub fn notes(&self) -> Result<Vec<NoteMeta>> {
        let mut st = self.conn.prepare(&format!("SELECT {META_COLS} FROM notes ORDER BY updated DESC")).map_err(err)?;
        let rows = st.query_map([], meta_row).map_err(err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(err)
    }

    pub fn folder(&self, id: i64) -> Result<Folder> {
        self.conn
            .query_row(&format!("SELECT {FOLDER_COLS} FROM folders WHERE id = ?1"), [id], folder_row)
            .optional()
            .map_err(err)?
            .ok_or_else(|| format!("Folder {id} doesn't exist"))
    }

    pub fn note_meta(&self, id: i64) -> Result<NoteMeta> {
        self.conn
            .query_row(&format!("SELECT {META_COLS} FROM notes WHERE id = ?1"), [id], meta_row)
            .optional()
            .map_err(err)?
            .ok_or_else(|| format!("Note {id} doesn't exist"))
    }

    pub fn note_exists(&self, id: i64) -> Result<bool> {
        self.conn
            .query_row("SELECT 1 FROM notes WHERE id = ?1", [id], |_| Ok(()))
            .optional()
            .map(|o| o.is_some())
            .map_err(err)
    }

    pub fn get_note(&self, id: i64) -> Result<NoteBody> {
        self.conn
            .query_row("SELECT id, body, sel_start, sel_end, scroll FROM notes WHERE id = ?1", [id], |r| {
                Ok(NoteBody { id: r.get(0)?, body: r.get(1)?, sel_start: r.get(2)?, sel_end: r.get(3)?, scroll: r.get(4)? })
            })
            .optional()
            .map_err(err)?
            .ok_or_else(|| format!("Note {id} doesn't exist"))
    }

    // ---- notes ----

    pub fn create_note(&self, folder_id: Option<i64>, body: &str, now: i64) -> Result<NoteMeta> {
        if let Some(f) = folder_id {
            self.folder(f)?;
        }
        self.conn
            .execute(
                "INSERT INTO notes(folder_id, title, body, created, updated) VALUES (?1, ?2, ?3, ?4, ?4)",
                params![folder_id, derive_title(body), body, now],
            )
            .map_err(err)?;
        self.note_meta(self.conn.last_insert_rowid())
    }

    /// Stores the body and its derived title. An unchanged body leaves `updated` alone, so
    /// flushes on blur or switch don't reshuffle the sidebar. Trashed notes still save: an
    /// edit may land just after the note was trashed and must not be lost or loop on errors.
    pub fn save_note(&self, id: i64, body: &str, now: i64) -> Result<NoteMeta> {
        self.conn
            .execute(
                "UPDATE notes SET body = ?2, title = ?3, updated = ?4 WHERE id = ?1 AND body IS NOT ?2",
                params![id, body, derive_title(body), now],
            )
            .map_err(err)?;
        self.note_meta(id)
    }

    pub fn save_view(&self, id: i64, sel_start: i64, sel_end: i64, scroll: f64) -> Result<()> {
        self.conn
            .execute(
                "UPDATE notes SET sel_start = ?2, sel_end = ?3, scroll = ?4 WHERE id = ?1",
                params![id, sel_start.max(0), sel_end.max(0), if scroll.is_finite() { scroll.max(0.0) } else { 0.0 }],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn move_note(&self, id: i64, folder_id: Option<i64>) -> Result<NoteMeta> {
        self.note_meta(id)?;
        if let Some(f) = folder_id {
            self.folder(f)?;
        }
        self.conn.execute("UPDATE notes SET folder_id = ?2 WHERE id = ?1", params![id, folder_id]).map_err(err)?;
        self.note_meta(id)
    }

    pub fn pin_note(&self, id: i64, pinned: bool) -> Result<NoteMeta> {
        self.note_meta(id)?;
        self.conn.execute("UPDATE notes SET pinned = ?2 WHERE id = ?1", params![id, pinned]).map_err(err)?;
        self.note_meta(id)
    }

    pub fn trash_note(&self, id: i64, now: i64) -> Result<NoteMeta> {
        self.note_meta(id)?;
        self.conn
            .execute("UPDATE notes SET trashed = ?2 WHERE id = ?1 AND trashed IS NULL", params![id, now])
            .map_err(err)?;
        self.note_meta(id)
    }

    /// Back out of the trash, to its old folder if that still exists, else to the root.
    pub fn restore_note(&self, id: i64) -> Result<NoteMeta> {
        let meta = self.note_meta(id)?;
        let folder = match meta.folder_id {
            Some(f) if self.folder(f).is_ok() => Some(f),
            _ => None,
        };
        self.conn
            .execute("UPDATE notes SET trashed = NULL, folder_id = ?2 WHERE id = ?1", params![id, folder])
            .map_err(err)?;
        self.note_meta(id)
    }

    /// Deletes for good, but only from the trash: a stray message can't wipe a live note.
    pub fn purge_note(&self, id: i64) -> Result<()> {
        if self.note_meta(id)?.trashed.is_none() {
            return Err("Only notes in the trash can be deleted for good".into());
        }
        self.conn.execute("DELETE FROM notes WHERE id = ?1", [id]).map_err(err)?;
        Ok(())
    }

    /// Deletes a note the page has walked away from, but only while it holds nothing worth
    /// keeping: live, unpinned and with a body that is all whitespace. The check is made on
    /// what is stored, so a stray or late message can never take text with it. Returns
    /// whether the note was deleted.
    pub fn discard_if_empty(&self, id: i64) -> Result<bool> {
        let meta = self.note_meta(id)?;
        if meta.trashed.is_some() || meta.pinned || !self.get_note(id)?.body.trim().is_empty() {
            return Ok(false);
        }
        self.conn.execute("DELETE FROM notes WHERE id = ?1", [id]).map_err(err)?;
        Ok(true)
    }

    pub fn empty_trash(&self) -> Result<()> {
        self.conn.execute("DELETE FROM notes WHERE trashed IS NOT NULL", []).map_err(err)?;
        Ok(())
    }

    /// Startup housekeeping: notes trashed more than 30 days before `now`. Returns how many.
    pub fn purge_old_trash(&self, now: i64) -> Result<usize> {
        self.conn
            .execute("DELETE FROM notes WHERE trashed IS NOT NULL AND trashed < ?1", [now - TRASH_KEEP_MS])
            .map_err(err)
    }

    // ---- folders ----

    pub fn create_folder(&self, parent_id: Option<i64>, name: &str) -> Result<Folder> {
        let name = clean_name(name)?;
        if let Some(p) = parent_id {
            self.folder(p)?;
        }
        self.conn
            .execute(
                "INSERT INTO folders(parent_id, name, sort) VALUES (?1, ?2, (SELECT COALESCE(MAX(sort), 0) + 1 FROM folders))",
                params![parent_id, name],
            )
            .map_err(err)?;
        self.folder(self.conn.last_insert_rowid())
    }

    pub fn rename_folder(&self, id: i64, name: &str) -> Result<Folder> {
        let name = clean_name(name)?;
        self.folder(id)?;
        self.conn.execute("UPDATE folders SET name = ?2 WHERE id = ?1", params![id, name]).map_err(err)?;
        self.folder(id)
    }

    /// Reparents a folder, refusing to put it inside itself or one of its own descendants.
    pub fn move_folder(&self, id: i64, parent_id: Option<i64>) -> Result<Folder> {
        self.folder(id)?;
        let mut cur = parent_id;
        while let Some(p) = cur {
            if p == id {
                return Err("Can't move a folder into itself".into());
            }
            cur = self.folder(p)?.parent_id;
        }
        self.conn.execute("UPDATE folders SET parent_id = ?2 WHERE id = ?1", params![id, parent_id]).map_err(err)?;
        self.folder(id)
    }

    pub fn set_folder_collapsed(&self, id: i64, collapsed: bool) -> Result<()> {
        self.folder(id)?;
        self.conn.execute("UPDATE folders SET collapsed = ?2 WHERE id = ?1", params![id, collapsed]).map_err(err)?;
        Ok(())
    }

    /// Deletes the folder and every folder under it. Their live notes go to the trash; all of
    /// their notes (trashed ones too) lose the folder, so a restore lands them in the root.
    pub fn delete_folder(&mut self, id: i64, now: i64) -> Result<()> {
        self.folder(id)?;
        let tx = self.conn.transaction().map_err(err)?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS doomed(id INTEGER PRIMARY KEY); DELETE FROM temp.doomed;",
        )
        .map_err(err)?;
        tx.execute(
            "INSERT INTO temp.doomed(id)
             WITH RECURSIVE sub(id) AS (SELECT ?1 UNION SELECT f.id FROM folders f JOIN sub ON f.parent_id = sub.id)
             SELECT id FROM sub",
            [id],
        )
        .map_err(err)?;
        tx.execute(
            "UPDATE notes SET trashed = COALESCE(trashed, ?1), folder_id = NULL
             WHERE folder_id IN (SELECT id FROM temp.doomed)",
            [now],
        )
        .map_err(err)?;
        // one statement: foreign keys are checked at its end, when no child is left behind
        tx.execute("DELETE FROM folders WHERE id IN (SELECT id FROM temp.doomed)", []).map_err(err)?;
        tx.execute("DELETE FROM temp.doomed", []).map_err(err)?;
        tx.commit().map_err(err)
    }

    // ---- search & state ----

    /// Case-insensitive substring search over live notes, newest first. Both sides go through
    /// sn_fold, so "über" finds "Über". Only the body is searched: the title is a piece of it.
    pub fn search(&self, query: &str) -> Result<Vec<SearchHit>> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let pat = format!("%{}%", like_escape(&fold(query)));
        let mut st = self
            .conn
            .prepare(
                "SELECT id, body FROM notes WHERE trashed IS NULL
                 AND sn_fold(body) LIKE ?1 ESCAPE '\\'
                 ORDER BY updated DESC LIMIT ?2",
            )
            .map_err(err)?;
        let rows = st
            .query_map(params![pat, SEARCH_MAX as i64], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(err)?;
        let mut hits = Vec::new();
        for row in rows {
            let (note_id, body) = row.map_err(err)?;
            hits.push(SearchHit { note_id, snippet: snippet(&body, query) });
        }
        Ok(hits)
    }

    pub fn get_state(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM state WHERE key = ?1", [key], |r| r.get(0))
            .optional()
            .map_err(err)
    }

    pub fn set_state(&self, key: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(v) => self.conn.execute(
                "INSERT INTO state(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, v],
            ),
            None => self.conn.execute("DELETE FROM state WHERE key = ?1", [key]),
        }
        .map_err(err)?;
        Ok(())
    }

    // ---- backups ----

    /// The daily safety copy: if the newest file in `dir` is more than a day old (or there is
    /// none), `VACUUM INTO` a dated copy, then keep only the newest seven. Returns the new
    /// file's name, if one was made.
    pub fn backup(&self, dir: &Path, now: i64) -> Result<Option<String>> {
        fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
        let names = backup_names(dir);
        let newest = names
            .iter()
            .filter_map(|n| fs::metadata(dir.join(n)).and_then(|m| m.modified()).ok())
            .max()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64);
        let made = if newest.is_some_and(|t| now - t < DAY_MS) {
            None
        } else {
            let (y, m, d, ..) = civil(now);
            let name = format!("notes-{y:04}-{m:02}-{d:02}.db");
            let path = dir.join(&name);
            // VACUUM INTO refuses to overwrite; a same-day file is stale here (clock moved)
            let _ = fs::remove_file(&path);
            self.conn.execute("VACUUM INTO ?1", [path.to_string_lossy()]).map_err(err)?;
            Some(name)
        };
        for old in backups_to_prune(backup_names(dir)) {
            fs::remove_file(dir.join(&old)).map_err(|e| format!("can't delete old backup {old}: {e}"))?;
        }
        Ok(made)
    }
}

fn backup_names(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_backup_name(n))
        .collect()
}

/// `notes-YYYY-MM-DD.db`: only files the app made itself are ever pruned.
fn is_backup_name(n: &str) -> bool {
    let b = n.as_bytes();
    n.len() == 19
        && n.starts_with("notes-")
        && n.ends_with(".db")
        && b[6..16].iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

/// The backups beyond the newest seven. The dates in the names sort chronologically.
pub fn backups_to_prune(mut names: Vec<String>) -> Vec<String> {
    names.retain(|n| is_backup_name(n));
    names.sort_unstable_by(|a, b| b.cmp(a));
    names.split_off(names.len().min(BACKUPS_KEPT))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        Db::open_in_memory().unwrap()
    }

    #[test]
    fn title_is_first_text_line() {
        assert_eq!(derive_title(""), "");
        assert_eq!(derive_title("\n   \n\t\n"), "");
        assert_eq!(derive_title("\n\n  hello world  \nsecond"), "hello world");
        assert_eq!(derive_title("## Heading\nbody"), "Heading");
        assert_eq!(derive_title("#   # spaced\n"), "spaced");
        assert_eq!(derive_title("###\n  next line"), "next line");
        assert_eq!(derive_title("a#b"), "a#b");
        assert_eq!(derive_title("line\r\nnext"), "line");
    }

    #[test]
    fn title_is_cut_on_char_boundaries() {
        let long = "é".repeat(200);
        let t = derive_title(&long);
        assert_eq!(t.chars().count(), 80);
        assert!(t.chars().all(|c| c == 'é'));
        let emoji = "😀".repeat(81);
        assert_eq!(derive_title(&emoji).chars().count(), 80);
        // trailing space left by the cut is trimmed
        let spaced = format!("{}  tail", "x".repeat(79));
        assert_eq!(derive_title(&spaced), "x".repeat(79));
    }

    #[test]
    fn like_escape_handles_wildcards() {
        assert_eq!(like_escape("100%"), "100\\%");
        assert_eq!(like_escape("a_b"), "a\\_b");
        assert_eq!(like_escape("c:\\x"), "c:\\\\x");
        assert_eq!(like_escape("plain"), "plain");
    }

    #[test]
    fn search_treats_wildcards_literally() {
        let d = db();
        let a = d.create_note(None, "price is 100% up", 1).unwrap();
        let b = d.create_note(None, "price is 1000 up", 2).unwrap();
        let c = d.create_note(None, "snake_case here", 3).unwrap();
        d.create_note(None, "snakeXcase here", 4).unwrap();
        let e = d.create_note(None, "path c:\\temp", 5).unwrap();
        let ids = |q: &str| d.search(q).unwrap().iter().map(|h| h.note_id).collect::<Vec<_>>();
        assert_eq!(ids("100%"), vec![a.id]);
        assert_eq!(ids("snake_case"), vec![c.id]);
        assert_eq!(ids("c:\\t"), vec![e.id]);
        assert_eq!(ids("PRICE"), vec![b.id, a.id]); // case-insensitive, newest first
        assert!(ids("   ").is_empty());
    }

    #[test]
    fn search_folds_non_ascii_case() {
        let d = db();
        let a = d.create_note(None, "Über alles", 1).unwrap();
        let b = d.create_note(None, "привет мир", 2).unwrap();
        let ids = |q: &str| d.search(q).unwrap().iter().map(|h| h.note_id).collect::<Vec<_>>();
        assert_eq!(ids("über"), vec![a.id]);
        assert_eq!(ids("ÜBER"), vec![a.id]);
        assert_eq!(ids("ПРИВЕТ"), vec![b.id]);
    }

    #[test]
    fn append_leaves_a_blank_line() {
        assert_eq!(append_text("", "x"), "x");
        assert_eq!(append_text("a", "x"), "a\n\nx");
        assert_eq!(append_text("a\n", "x"), "a\n\nx");
    }

    #[test]
    fn search_skips_trash_and_makes_snippets() {
        let d = db();
        let a = d.create_note(None, "title\nsome line with Needle inside", 1).unwrap();
        let t = d.create_note(None, "needle in trash", 2).unwrap();
        d.trash_note(t.id, 3).unwrap();
        let hits = d.search("needle").unwrap();
        assert_eq!(hits, vec![SearchHit { note_id: a.id, snippet: "some line with Needle inside".into() }]);
    }

    #[test]
    fn snippet_windows_long_lines() {
        let line = format!("{}needle{}", "a".repeat(100), "b".repeat(100));
        let s = snippet(&line, "NEEDLE");
        assert!(s.starts_with('…') && s.ends_with('…'));
        assert!(s.contains("needle"));
        assert_eq!(s.chars().count(), SNIPPET_LEN + 2);
        // match near the end: the window still has ~60 chars, ending at the line end
        let tail = format!("{}needle", "a".repeat(100));
        let s = snippet(&tail, "needle");
        assert!(s.starts_with('…') && s.ends_with("needle"));
        assert_eq!(s.chars().count(), SNIPPET_LEN + 1);
        // multibyte text around the match
        let s = snippet(&format!("{}ünïcode{}", "ö".repeat(80), "ä".repeat(80)), "ÜNÏ");
        assert!(s.contains("ünïcode"));
    }

    #[test]
    fn save_only_bumps_updated_on_change() {
        let d = db();
        let n = d.create_note(None, "", 10).unwrap();
        assert_eq!((n.title.as_str(), n.updated), ("", 10));
        let n = d.save_note(n.id, "# Groceries\nmilk", 20).unwrap();
        assert_eq!((n.title.as_str(), n.updated), ("Groceries", 20));
        let n = d.save_note(n.id, "# Groceries\nmilk", 30).unwrap();
        assert_eq!(n.updated, 20);
        assert_eq!(d.get_note(n.id).unwrap().body, "# Groceries\nmilk");
        assert!(d.save_note(999, "x", 1).is_err());
    }

    #[test]
    fn view_state_roundtrips() {
        let d = db();
        let n = d.create_note(None, "hello", 1).unwrap();
        d.save_view(n.id, 2, 4, 33.5).unwrap();
        let b = d.get_note(n.id).unwrap();
        assert_eq!((b.sel_start, b.sel_end, b.scroll), (2, 4, 33.5));
    }

    #[test]
    fn folder_cycles_are_refused() {
        let d = db();
        let a = d.create_folder(None, "A").unwrap();
        let b = d.create_folder(Some(a.id), "B").unwrap();
        let c = d.create_folder(Some(b.id), "C").unwrap();
        assert!(d.move_folder(a.id, Some(a.id)).is_err());
        assert!(d.move_folder(a.id, Some(c.id)).is_err());
        assert!(d.move_folder(b.id, Some(c.id)).is_err());
        assert!(d.move_folder(a.id, Some(12345)).is_err());
        assert_eq!(d.move_folder(c.id, None).unwrap().parent_id, None);
        assert_eq!(d.move_folder(a.id, Some(c.id)).unwrap().parent_id, Some(c.id));
    }

    #[test]
    fn folder_names_are_trimmed_and_required() {
        let d = db();
        assert!(d.create_folder(None, "   ").is_err());
        let f = d.create_folder(None, "  Work ").unwrap();
        assert_eq!(f.name, "Work");
        assert!(d.rename_folder(f.id, "").is_err());
        assert_eq!(d.rename_folder(f.id, "Home").unwrap().name, "Home");
        d.set_folder_collapsed(f.id, true).unwrap();
        assert!(d.folder(f.id).unwrap().collapsed);
    }

    #[test]
    fn delete_folder_trashes_nested_notes() {
        let mut d = db();
        let a = d.create_folder(None, "A").unwrap();
        let b = d.create_folder(Some(a.id), "B").unwrap();
        let keep = d.create_folder(None, "Keep").unwrap();
        let in_a = d.create_note(Some(a.id), "in a", 1).unwrap();
        let in_b = d.create_note(Some(b.id), "in b", 1).unwrap();
        let old = d.create_note(Some(b.id), "already trashed", 1).unwrap();
        d.trash_note(old.id, 5).unwrap();
        let safe = d.create_note(Some(keep.id), "safe", 1).unwrap();
        let root = d.create_note(None, "root", 1).unwrap();

        d.delete_folder(a.id, 100).unwrap();

        let folders: Vec<i64> = d.folders().unwrap().iter().map(|f| f.id).collect();
        assert_eq!(folders, vec![keep.id]);
        for id in [in_a.id, in_b.id] {
            let m = d.note_meta(id).unwrap();
            assert_eq!((m.trashed, m.folder_id), (Some(100), None));
        }
        assert_eq!(d.note_meta(old.id).unwrap().trashed, Some(5)); // keeps its own trash time
        assert_eq!(d.note_meta(safe.id).unwrap().trashed, None);
        assert_eq!(d.note_meta(safe.id).unwrap().folder_id, Some(keep.id));
        assert_eq!(d.note_meta(root.id).unwrap().trashed, None);
        assert!(d.delete_folder(a.id, 100).is_err());
        // and again: the temp table is reused cleanly
        d.delete_folder(keep.id, 200).unwrap();
        assert!(d.folders().unwrap().is_empty());
    }

    #[test]
    fn restore_goes_to_root_when_folder_is_gone() {
        let mut d = db();
        let f = d.create_folder(None, "F").unwrap();
        let g = d.create_folder(None, "G").unwrap();
        let n = d.create_note(Some(f.id), "x", 1).unwrap();
        let m = d.create_note(Some(g.id), "y", 1).unwrap();
        d.trash_note(n.id, 2).unwrap();
        d.trash_note(m.id, 2).unwrap();
        d.delete_folder(f.id, 3).unwrap();
        let r = d.restore_note(n.id).unwrap();
        assert_eq!((r.trashed, r.folder_id), (None, None));
        let r = d.restore_note(m.id).unwrap();
        assert_eq!((r.trashed, r.folder_id), (None, Some(g.id)));
    }

    #[test]
    fn purge_only_from_trash() {
        let d = db();
        let n = d.create_note(None, "x", 1).unwrap();
        assert!(d.purge_note(n.id).is_err());
        d.trash_note(n.id, 2).unwrap();
        d.purge_note(n.id).unwrap();
        assert!(!d.note_exists(n.id).unwrap());

        let a = d.create_note(None, "a", 1).unwrap();
        let b = d.create_note(None, "b", 1).unwrap();
        d.trash_note(a.id, 2).unwrap();
        d.empty_trash().unwrap();
        assert!(!d.note_exists(a.id).unwrap());
        assert!(d.note_exists(b.id).unwrap());
    }

    #[test]
    fn only_empty_live_unpinned_notes_are_discarded() {
        let d = db();
        let empty = d.create_note(None, "", 1).unwrap();
        assert!(d.discard_if_empty(empty.id).unwrap());
        assert!(!d.note_exists(empty.id).unwrap());

        let blank = d.create_note(None, "  \n\t\r\n ", 1).unwrap();
        assert!(d.discard_if_empty(blank.id).unwrap());
        assert!(!d.note_exists(blank.id).unwrap());

        // "Untitled" in the sidebar but not empty: heading marks are still text
        let marks = d.create_note(None, "###", 1).unwrap();
        assert!(!d.discard_if_empty(marks.id).unwrap());
        assert!(d.note_exists(marks.id).unwrap());

        let text = d.create_note(None, "", 1).unwrap();
        d.save_note(text.id, "\n\nhello", 2).unwrap();
        assert!(!d.discard_if_empty(text.id).unwrap());
        assert!(d.note_exists(text.id).unwrap());

        let pinned = d.create_note(None, "", 1).unwrap();
        d.pin_note(pinned.id, true).unwrap();
        assert!(!d.discard_if_empty(pinned.id).unwrap());
        assert!(d.note_exists(pinned.id).unwrap());

        // an empty note in the trash stays, so its Undo toast still works
        let trashed = d.create_note(None, "", 1).unwrap();
        d.trash_note(trashed.id, 2).unwrap();
        assert!(!d.discard_if_empty(trashed.id).unwrap());
        assert!(d.note_exists(trashed.id).unwrap());

        assert!(d.discard_if_empty(9999).is_err());
    }

    #[test]
    fn old_trash_is_purged() {
        let d = db();
        let now = 100 * DAY_MS;
        let old = d.create_note(None, "old", 1).unwrap();
        let recent = d.create_note(None, "recent", 1).unwrap();
        let live = d.create_note(None, "live", 1).unwrap();
        d.trash_note(old.id, now - 31 * DAY_MS).unwrap();
        d.trash_note(recent.id, now - 29 * DAY_MS).unwrap();
        assert_eq!(d.purge_old_trash(now).unwrap(), 1);
        assert!(!d.note_exists(old.id).unwrap());
        assert!(d.note_exists(recent.id).unwrap());
        assert!(d.note_exists(live.id).unwrap());
    }

    #[test]
    fn moving_and_pinning_validate_ids() {
        let d = db();
        let f = d.create_folder(None, "F").unwrap();
        let n = d.create_note(None, "x", 1).unwrap();
        assert_eq!(d.move_note(n.id, Some(f.id)).unwrap().folder_id, Some(f.id));
        assert!(d.move_note(n.id, Some(999)).is_err());
        assert!(d.create_note(Some(999), "", 1).is_err());
        assert!(d.pin_note(n.id, true).unwrap().pinned);
        assert!(d.pin_note(999, true).is_err());
    }

    #[test]
    fn state_roundtrips() {
        let d = db();
        assert_eq!(d.get_state("open_note").unwrap(), None);
        d.set_state("open_note", Some("4")).unwrap();
        d.set_state("open_note", Some("5")).unwrap();
        assert_eq!(d.get_state("open_note").unwrap().as_deref(), Some("5"));
        d.set_state("open_note", None).unwrap();
        assert_eq!(d.get_state("open_note").unwrap(), None);
    }

    #[test]
    fn prune_keeps_newest_seven() {
        let mut names: Vec<String> = (1..=10).map(|d| format!("notes-2026-01-{d:02}.db")).collect();
        names.push("notes-manual.db".into());
        names.push("other.txt".into());
        let mut gone = backups_to_prune(names);
        gone.sort();
        assert_eq!(gone, vec!["notes-2026-01-01.db", "notes-2026-01-02.db", "notes-2026-01-03.db"]);
        assert!(backups_to_prune(vec!["notes-2026-01-01.db".into()]).is_empty());
    }

    #[test]
    fn backup_writes_a_dated_copy_once_a_day() {
        let dir = std::env::temp_dir().join(format!("sublime-notes-test-{}-{}", std::process::id(), now_ms()));
        let src = dir.join("src.db");
        fs::create_dir_all(&dir).unwrap();
        let d = Db::open(&src).unwrap();
        d.create_note(None, "backed up", 1).unwrap();
        let backups = dir.join("backups");
        let now = now_ms();
        let made = d.backup(&backups, now).unwrap().expect("first backup");
        let (y, m, day, ..) = civil(now);
        assert_eq!(made, format!("notes-{y:04}-{m:02}-{day:02}.db"));
        // the copy is a working database with the note in it
        let copy = Db::open(&backups.join(&made)).unwrap();
        assert_eq!(copy.notes().unwrap()[0].title, "backed up");
        drop(copy);
        // fresh backup exists: nothing new today
        assert_eq!(d.backup(&backups, now).unwrap(), None);
        drop(d);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        // 2024-02-29T12:34:56Z
        assert_eq!(civil(1_709_210_096_000), (2024, 2, 29, 12, 34, 56));
        assert_eq!(civil(1_798_675_200_000), (2026, 12, 31, 0, 0, 0));
    }
}
