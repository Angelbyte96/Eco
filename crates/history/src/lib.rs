//! Dictation history stored in SQLite at [`eco_core::AppPaths::history_db`].
//!
//! Every finished dictation saves its date, duration, audio path and text
//! (S12). Edits made in the editor are written back with [`History::update_text`].
//! Nothing here knows about the UI: entries are plain [`HistoryItem`] values.
//!
//! The schema is versioned in a `schema_version` table so future migrations can
//! run in order on existing databases.

use std::path::{Path, PathBuf};
use std::time::Duration;

use eco_core::HistoryItem;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

/// Schema version written by this build.
pub const SCHEMA_VERSION: u32 = 2;

/// Migrations, applied in order; index + 1 is the version they reach.
const MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS dictations (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        created_at TEXT NOT NULL,
        duration_ms INTEGER NOT NULL,
        audio_path TEXT NOT NULL,
        text TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_dictations_created ON dictations (created_at DESC, id DESC);",
    // v2 (rediseño S9): the «editado» mark; existing entries start unedited.
    // Runs in the same transaction as its version bump, so it never runs twice.
    "ALTER TABLE dictations ADD COLUMN edited INTEGER NOT NULL DEFAULT 0;",
];

/// A dictation about to be stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEntry {
    /// RFC 3339 timestamp in local time.
    pub created_at: String,
    pub duration: Duration,
    pub audio_path: PathBuf,
    pub text: String,
}

/// Creates `path` with mode `0600` when missing and tightens it otherwise; any
/// sidecar SQLite left behind (`-wal`, `-shm`, `-journal`) is tightened too.
#[cfg(unix)]
fn make_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    // An empty file is a valid new SQLite database.
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        match std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o600)) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn make_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Failures opening or using the history database.
#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error("no se pudo abrir el historial en {path}: {source}")]
    Open {
        path: PathBuf,
        source: rusqlite::Error,
    },
    #[error("no se pudo usar el historial: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error(
        "el historial fue creado por una versión más nueva de Eco (esquema {found}, esta versión admite hasta {supported}); actualizá Eco para usarlo"
    )]
    NewerSchema { found: u32, supported: u32 },
}

/// SQLite-backed history.
pub struct History {
    conn: Connection,
}

impl History {
    /// Opens (and migrates) the database at `path`.
    ///
    /// On Unix the file is private to its owner (mode `0600`): a new database
    /// is created that way and an existing one with wider permissions is
    /// tightened before SQLite opens it, so the dictated text is never readable
    /// by other users. SQLite gives its `-wal`/`-journal` files the same mode.
    /// If the permissions cannot be changed, a warning is logged and the
    /// history opens anyway.
    pub fn open(path: &Path) -> Result<Self, HistoryError> {
        // Review R4-002: a file system that refuses chmod must not make a
        // usable history unavailable, and a path SQLite cannot open keeps
        // reporting SQLite's own error.
        if let Err(err) = make_private(path) {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "no se pudieron restringir los permisos del historial"
            );
        }
        let conn = Connection::open(path).map_err(|source| HistoryError::Open {
            path: path.to_path_buf(),
            source,
        })?;
        let history = Self { conn };
        history.migrate()?;
        Ok(history)
    }

    /// Opens a private in-memory database (tests and previews).
    pub fn in_memory() -> Result<Self, HistoryError> {
        let history = Self {
            conn: Connection::open_in_memory()?,
        };
        history.migrate()?;
        Ok(history)
    }

    fn migrate(&self) -> Result<(), HistoryError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);",
        )?;
        let current: u32 = self.conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_version",
            [],
            |row| row.get(0),
        )?;
        // Never write into a schema we do not understand (e.g. after a downgrade).
        if current > SCHEMA_VERSION {
            return Err(HistoryError::NewerSchema {
                found: current,
                supported: SCHEMA_VERSION,
            });
        }
        for (index, sql) in MIGRATIONS.iter().enumerate() {
            let version = index as u32 + 1;
            if version <= current {
                continue;
            }
            // DDL and its version bump commit together: an interruption leaves
            // the old version and nothing applied, so the retry starts clean.
            // IMMEDIATE takes the write lock first, and the version is read
            // again inside it: a second Eco opening the same file at once waits
            // and then skips the step instead of adding the column twice.
            let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            let applied: u32 = tx.query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_version",
                [],
                |row| row.get(0),
            )?;
            if applied >= version {
                tx.commit()?;
                continue;
            }
            tx.execute_batch(sql)?;
            tx.execute(
                "INSERT INTO schema_version (version) VALUES (?1)",
                params![version],
            )?;
            tx.commit()?;
        }
        Ok(())
    }

    /// Current schema version of the open database.
    pub fn schema_version(&self) -> Result<u32, HistoryError> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_version",
            [],
            |row| row.get(0),
        )?)
    }

    /// Stores a finished dictation and returns its id.
    pub fn insert(&self, entry: &NewEntry) -> Result<i64, HistoryError> {
        let duration_ms = i64::try_from(entry.duration.as_millis()).unwrap_or(i64::MAX);
        self.conn.execute(
            "INSERT INTO dictations (created_at, duration_ms, audio_path, text)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                entry.created_at,
                duration_ms,
                entry.audio_path.to_string_lossy(),
                entry.text
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Saves the edited text of an entry. Returns whether it existed.
    ///
    /// A text that differs from the stored one marks the entry «editado»
    /// (rediseño S9); saving the same text keeps the mark as it was.
    pub fn update_text(&self, id: i64, text: &str) -> Result<bool, HistoryError> {
        let changed = self.conn.execute(
            "UPDATE dictations SET edited = (edited OR text <> ?2), text = ?2 WHERE id = ?1",
            params![id, text],
        )?;
        Ok(changed > 0)
    }

    /// One entry by id.
    pub fn get(&self, id: i64) -> Result<Option<HistoryItem>, HistoryError> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, created_at, duration_ms, audio_path, text, edited
                 FROM dictations WHERE id = ?1",
                params![id],
                row_to_item,
            )
            .optional()?)
    }

    /// Every entry, newest first (by date, then insertion order).
    pub fn list(&self) -> Result<Vec<HistoryItem>, HistoryError> {
        let mut statement = self.conn.prepare(
            "SELECT id, created_at, duration_ms, audio_path, text, edited
             FROM dictations ORDER BY created_at DESC, id DESC",
        )?;
        let items = statement.query_map([], row_to_item)?;
        let mut list = Vec::new();
        for item in items {
            list.push(item?);
        }
        Ok(list)
    }

    /// Deletes exactly these entries in one transaction (S4) and returns how
    /// many rows existed. An id that is already gone is not an error: the
    /// caller plans ids from the list it just read.
    pub fn delete_by_ids(&self, ids: &[i64]) -> Result<usize, HistoryError> {
        let tx = self.conn.unchecked_transaction()?;
        let mut deleted = 0;
        {
            let mut statement = tx.prepare("DELETE FROM dictations WHERE id = ?1")?;
            for id in ids {
                deleted += statement.execute(params![id])?;
            }
        }
        tx.commit()?;
        Ok(deleted)
    }
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryItem> {
    let duration_ms: i64 = row.get(2)?;
    Ok(HistoryItem {
        id: row.get(0)?,
        created_at: row.get(1)?,
        duration: Duration::from_millis(u64::try_from(duration_ms).unwrap_or(0)),
        audio_path: PathBuf::from(row.get::<_, String>(3)?),
        text: row.get(4)?,
        edited: row.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(created_at: &str, text: &str) -> NewEntry {
        NewEntry {
            created_at: created_at.into(),
            duration: Duration::from_millis(42_500),
            audio_path: PathBuf::from("/tmp/dictado.wav"),
            text: text.into(),
        }
    }

    fn temp_db() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history.sqlite3");
        (dir, path)
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .expect("metadatos")
            .permissions()
            .mode()
            & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn a_new_database_is_created_readable_only_by_its_owner() {
        let (_dir, path) = temp_db();
        let history = History::open(&path).expect("abrir historial");
        history
            .insert(&entry("2026-12-16T10:00:00-06:00", "privado"))
            .expect("insertar");
        assert_eq!(mode_of(&path), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_database_with_wider_permissions_is_tightened_and_kept() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, path) = temp_db();
        let history = History::open(&path).expect("abrir historial");
        history
            .insert(&entry("2026-12-16T10:00:00-06:00", "guardado"))
            .expect("insertar");
        drop(history);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");

        let reopened = History::open(&path).expect("reabrir historial");
        assert_eq!(mode_of(&path), 0o600);
        let texts: Vec<String> = reopened
            .list()
            .expect("lista")
            .into_iter()
            .map(|item| item.text)
            .collect();
        assert_eq!(texts, vec!["guardado".to_string()]);
    }

    /// Review R4-002: failing to tighten the permissions never hides the
    /// real open error (or makes a usable history unavailable).
    #[test]
    fn an_unopenable_path_still_reports_the_open_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = History::open(dir.path())
            .err()
            .expect("un directorio no es un historial");
        assert!(matches!(err, HistoryError::Open { .. }), "{err:?}");
    }

    #[cfg(unix)]
    #[test]
    fn leftover_sqlite_sidecars_are_made_private() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, path) = temp_db();
        std::fs::write(&path, b"").expect("base vacía");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("chmod base");
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut raw = path.as_os_str().to_owned();
            raw.push(suffix);
            let side = PathBuf::from(raw);
            std::fs::write(&side, b"").expect("sidecar");
            std::fs::set_permissions(&side, std::fs::Permissions::from_mode(0o644)).expect("chmod");
            History::open(&path).expect("abrir historial");
            if side.exists() {
                assert_eq!(
                    mode_of(&side) & 0o077,
                    0,
                    "{suffix} quedó legible por otros"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_history_path_creates_its_target_private() {
        let (dir, path) = temp_db();
        let link = dir.path().join("enlace.sqlite3");
        std::os::unix::fs::symlink(&path, &link).expect("symlink");
        History::open(&link).expect("abrir por enlace");
        assert_eq!(mode_of(&path), 0o600, "el destino sigue al enlace, privado");
    }

    #[test]
    fn empty_database_migrates_to_the_current_version() {
        let (_dir, path) = temp_db();
        let history = History::open(&path).expect("abrir historial");
        assert_eq!(history.schema_version().expect("version"), SCHEMA_VERSION);
        assert!(history.list().expect("lista").is_empty());
        // Reopening keeps the version and does not re-run the migration.
        drop(history);
        let reopened = History::open(&path).expect("reabrir historial");
        assert_eq!(reopened.schema_version().expect("version"), SCHEMA_VERSION);
    }

    #[test]
    fn a_newer_schema_version_is_refused_instead_of_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history.sqlite3");
        drop(History::open(&path).expect("abrir"));
        {
            let conn = Connection::open(&path).expect("conexión");
            conn.execute(
                "INSERT INTO schema_version (version) VALUES (?1)",
                params![SCHEMA_VERSION + 1],
            )
            .expect("versión futura");
        }
        match History::open(&path) {
            Err(HistoryError::NewerSchema { found, supported }) => {
                assert_eq!((found, supported), (SCHEMA_VERSION + 1, SCHEMA_VERSION));
            }
            Err(other) => panic!("se esperaba NewerSchema, se obtuvo: {other}"),
            Ok(_) => panic!("un esquema más nuevo no debe abrirse para escribir"),
        }
        let conn = Connection::open(&path).expect("conexión");
        let rows: u32 = conn
            .query_row("SELECT COUNT(*) FROM schema_version", [], |row| row.get(0))
            .expect("contar");
        // One row per migration plus the future version inserted above.
        assert_eq!(
            rows,
            SCHEMA_VERSION + 1,
            "las filas de versión quedan intactas"
        );
    }

    #[test]
    fn interrupted_first_migration_reopens_and_is_usable() {
        let (_dir, path) = temp_db();
        {
            let conn = Connection::open(&path).expect("abrir sqlite");
            // Primer intento de migración interrumpido: `dictations` existe,
            // el índice y la versión no.
            conn.execute_batch(
                "CREATE TABLE dictations (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    created_at TEXT NOT NULL,
                    duration_ms INTEGER NOT NULL,
                    audio_path TEXT NOT NULL,
                    text TEXT NOT NULL
                );
                CREATE TABLE schema_version (version INTEGER NOT NULL);",
            )
            .expect("simular migración interrumpida");
        }
        let history = History::open(&path).expect("reabrir historial");
        assert_eq!(history.schema_version().expect("version"), SCHEMA_VERSION);
        let id = history
            .insert(&entry("2026-12-13T21:15:00-03:00", "texto"))
            .expect("insertar");
        assert_eq!(
            history.get(id).expect("leer").expect("existe").text,
            "texto"
        );
    }

    #[test]
    fn a_version_one_history_migrates_keeping_its_entries_unedited() {
        // Rediseño S9: existing databases gain the «editado» mark without
        // losing or changing any entry.
        let (_dir, path) = temp_db();
        {
            let conn = Connection::open(&path).expect("abrir sqlite");
            conn.execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                INSERT INTO schema_version (version) VALUES (1);",
            )
            .expect("versión 1");
            conn.execute_batch(MIGRATIONS[0]).expect("tabla v1");
            conn.execute(
                "INSERT INTO dictations (created_at, duration_ms, audio_path, text)
                 VALUES ('2026-12-13T21:15:00-03:00', 42500, '/tmp/viejo.wav', 'texto viejo')",
                [],
            )
            .expect("fila v1");
        }
        let history = History::open(&path).expect("migrar a v2");
        assert_eq!(history.schema_version().expect("version"), 2);
        let items = history.list().expect("lista");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "texto viejo");
        assert_eq!(items[0].created_at, "2026-12-13T21:15:00-03:00");
        assert_eq!(items[0].duration, Duration::from_millis(42_500));
        assert_eq!(items[0].audio_path, PathBuf::from("/tmp/viejo.wav"));
        assert!(!items[0].edited);
    }

    #[test]
    fn changing_the_text_marks_the_entry_edited_and_saving_the_same_text_does_not() {
        // Rediseño S9: copying saves the text too; only a real change marks it.
        let history = History::in_memory().expect("historial");
        let id = history
            .insert(&entry("2026-12-13T21:15:00-03:00", "original"))
            .expect("insertar");
        assert!(!history.get(id).expect("leer").expect("existe").edited);
        assert!(history.update_text(id, "original").expect("guardar igual"));
        assert!(!history.get(id).expect("leer").expect("existe").edited);
        assert!(history.update_text(id, "corregido").expect("editar"));
        let stored = history.get(id).expect("leer").expect("existe");
        assert_eq!(stored.text, "corregido");
        assert!(stored.edited);
        assert!(history.list().expect("lista")[0].edited);
        // Saving the edited text again keeps the mark.
        assert!(history.update_text(id, "corregido").expect("guardar igual"));
        assert!(history.get(id).expect("leer").expect("existe").edited);
    }

    #[test]
    fn a_v1_history_with_rows_migrates_keeping_every_field_and_defaults_unedited() {
        // Verifier probe (rediseño S9).
        let (_dir, path) = temp_db();
        {
            let conn = Connection::open(&path).expect("abrir sqlite");
            conn.execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version (version) VALUES (1);",
            )
            .expect("versión 1");
            conn.execute_batch(MIGRATIONS[0]).expect("tabla v1");
            for (created, duration, audio, text) in [
                (
                    "2026-12-13T21:15:00-03:00",
                    42_500_i64,
                    "/tmp/a.wav",
                    String::from("Hola, ¿qué tal?"),
                ),
                (
                    "2026-12-12T09:00:00-03:00",
                    0_i64,
                    "/tmp/b.wav",
                    String::new(),
                ),
                (
                    "2026-12-11T23:59:59-03:00",
                    3_600_000_i64,
                    "/espacio/ñandú.wav",
                    "larga ".repeat(300),
                ),
            ] {
                conn.execute(
                    "INSERT INTO dictations (created_at, duration_ms, audio_path, text) VALUES (?1, ?2, ?3, ?4)",
                    params![created, duration, audio, text],
                )
                .expect("fila v1");
            }
        }
        let history = History::open(&path).expect("migrar a v2");
        let items = history.list().expect("lista");
        assert_eq!(
            items.iter().map(|item| item.id).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(items[0].duration, Duration::from_millis(42_500));
        assert_eq!(items[1].text, "", "el texto vacío se conserva");
        assert_eq!(items[1].duration, Duration::from_millis(0));
        assert_eq!(items[2].audio_path, PathBuf::from("/espacio/ñandú.wav"));
        assert_eq!(items[2].text, "larga ".repeat(300));
        assert!(items.iter().all(|item| !item.edited));
        drop(history);
        let reopened = History::open(&path).expect("reabrir");
        assert_eq!(reopened.list().expect("lista").len(), 3);
        drop(reopened);
        let rows: u32 = Connection::open(&path)
            .expect("conexión")
            .query_row("SELECT COUNT(*) FROM schema_version", [], |row| row.get(0))
            .expect("contar");
        assert_eq!(rows, 2, "la migración no se reaplica");
    }

    #[test]
    fn a_second_open_racing_the_migration_skips_the_applied_step() {
        // Verifier advisory (rediseño S9): two Eco processes opening a v1 file
        // at once must not add the `edited` column twice.
        let (_dir, path) = temp_db();
        {
            let conn = Connection::open(&path).expect("abrir sqlite");
            conn.execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version (version) VALUES (1);",
            )
            .expect("versión 1");
            conn.execute_batch(MIGRATIONS[0]).expect("tabla v1");
        }
        // The barrier releases every thread at once (review R3-001), so the
        // opens really overlap instead of running one after another.
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    History::open(&path)
                        .map(|_| ())
                        .map_err(|err| err.to_string())
                })
            })
            .collect();
        for handle in handles {
            handle
                .join()
                .expect("hilo")
                .expect("cada apertura migra o salta");
        }
        let history = History::open(&path).expect("abrir");
        assert_eq!(history.schema_version().expect("version"), 2);
    }

    #[test]
    fn reverting_an_edit_keeps_the_mark_and_an_unknown_id_changes_nothing() {
        // Verifier probe (rediseño S9).
        let history = History::in_memory().expect("historial");
        let id = history
            .insert(&entry("2026-12-13T21:15:00-03:00", "original"))
            .expect("insertar");
        assert!(history.update_text(id, "corregido").expect("editar"));
        assert!(history.update_text(id, "original").expect("revertir"));
        let row = history.get(id).expect("leer").expect("existe");
        assert_eq!(row.text, "original");
        assert!(
            row.edited,
            "«editado» no se borra al volver al texto original"
        );
        assert!(!history.update_text(id + 1, "x").expect("desconocido"));
        assert_eq!(history.list().expect("lista").len(), 1);
    }

    #[test]
    fn insert_stores_date_duration_audio_and_text() {
        let (_dir, path) = temp_db();
        let history = History::open(&path).expect("abrir historial");
        let id = history
            .insert(&entry("2026-12-13T21:15:00-03:00", "Hola, ¿qué tal?"))
            .expect("insertar");
        let stored = history.get(id).expect("leer").expect("existe");
        assert_eq!(stored.id, id);
        assert_eq!(stored.created_at, "2026-12-13T21:15:00-03:00");
        assert_eq!(stored.duration, Duration::from_millis(42_500));
        assert_eq!(stored.audio_path, PathBuf::from("/tmp/dictado.wav"));
        assert_eq!(stored.text, "Hola, ¿qué tal?");
    }

    #[test]
    fn editing_updates_the_stored_text() {
        let (_dir, path) = temp_db();
        let history = History::open(&path).expect("abrir historial");
        let id = history
            .insert(&entry("2026-12-13T21:15:00-03:00", "texto original"))
            .expect("insertar");
        assert!(history.update_text(id, "texto corregido").expect("editar"));
        assert_eq!(
            history.get(id).expect("leer").expect("existe").text,
            "texto corregido"
        );
        assert!(!history.update_text(id + 1, "otro").expect("editar"));
    }

    #[test]
    fn list_returns_newest_first() {
        let (_dir, path) = temp_db();
        let history = History::open(&path).expect("abrir historial");
        let older = history
            .insert(&entry("2026-12-12T10:00:00-03:00", "ayer"))
            .expect("insertar");
        let newer = history
            .insert(&entry("2026-12-13T21:15:00-03:00", "hoy"))
            .expect("insertar");
        let ids: Vec<i64> = history
            .list()
            .expect("lista")
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(ids, vec![newer, older]);
    }

    #[test]
    fn deleting_by_ids_removes_only_the_planned_rows() {
        let (_dir, path) = temp_db();
        let history = History::open(&path).expect("abrir historial");
        let first = history
            .insert(&entry("2026-12-11T10:00:00-03:00", "uno"))
            .expect("insertar");
        let kept = history
            .insert(&entry("2026-12-12T10:00:00-03:00", "dos"))
            .expect("insertar");
        let last = history
            .insert(&entry("2026-12-13T10:00:00-03:00", "tres"))
            .expect("insertar");

        assert_eq!(history.delete_by_ids(&[first, last]).expect("borrar"), 2);

        assert!(history.get(first).expect("leer").is_none());
        assert!(history.get(last).expect("leer").is_none());
        let remaining = history.get(kept).expect("leer").expect("existe");
        assert_eq!(remaining.text, "dos");
        let ids: Vec<i64> = history
            .list()
            .expect("lista")
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(ids, vec![kept]);
    }

    #[test]
    fn deleting_with_no_ids_changes_nothing() {
        let (_dir, path) = temp_db();
        let history = History::open(&path).expect("abrir historial");
        let id = history
            .insert(&entry("2026-12-13T10:00:00-03:00", "uno"))
            .expect("insertar");

        assert_eq!(history.delete_by_ids(&[]).expect("borrar"), 0);
        assert!(history.get(id).expect("leer").is_some());
    }

    #[test]
    fn deleting_unknown_ids_only_removes_the_existing_rows() {
        let (_dir, path) = temp_db();
        let history = History::open(&path).expect("abrir historial");
        let id = history
            .insert(&entry("2026-12-13T10:00:00-03:00", "uno"))
            .expect("insertar");

        assert_eq!(history.delete_by_ids(&[id, id + 1]).expect("borrar"), 1);
        assert!(history.get(id).expect("leer").is_none());
        assert!(history.list().expect("lista").is_empty());
    }

    #[test]
    fn same_timestamp_keeps_the_newest_insertion_first() {
        let (_dir, path) = temp_db();
        let history = History::open(&path).expect("abrir historial");
        let first = history
            .insert(&entry("2026-12-13T21:15:00-03:00", "uno"))
            .expect("insertar");
        let second = history
            .insert(&entry("2026-12-13T21:15:00-03:00", "dos"))
            .expect("insertar");
        let ids: Vec<i64> = history
            .list()
            .expect("lista")
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(ids, vec![second, first]);
    }
}
