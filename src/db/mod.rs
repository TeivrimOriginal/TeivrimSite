pub mod pool;

use crate::error::{log_error, log_info, log_warn, now_ts};
use pool::{Pool, PooledConn};
use rusqlite::Connection;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub use pool::PoolError;

pub struct Db {
    pool: Arc<Pool>,
    /// False when the bundled SQLite was built without FTS5. Search then falls
    /// back to LIKE scans instead of hard-failing at boot.
    fts: AtomicBool,
}

/// Handle handed to request handlers. Cheap to clone (one `Arc` bump).
#[derive(Clone)]
pub struct Handle(Arc<Db>);

impl Handle {
    /// Blocking call. Must be used inside `web::block`.
    pub fn conn(&self) -> Result<PooledConn<'_>, PoolError> {
        self.0.pool.get()
    }

    /// Convenience for read-only work that maps the SQLite error into
    /// [`PoolError`], so the success type is the closure's value.
    pub fn with<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, rusqlite::Error>,
    ) -> Result<T, PoolError> {
        let conn = self.conn()?;
        f(&conn).map_err(|e| {
            log_error(&format!("sqlite: {}", e));
            PoolError::Init(e.to_string())
        })
    }

    pub fn fts_enabled(&self) -> bool {
        self.0.fts.load(Ordering::Relaxed)
    }
}

impl Db {
    /// Opens the database, applies the schema, and returns the shared handle.
    ///
    /// Named `open` rather than `new` because the result is a `Handle` wrapping
    /// an `Arc`, not the `Db` itself: what the rest of the program holds is the
    /// cheap, shareable thing.
    pub fn open(db_path: &Path, pool_size: u32) -> Result<Handle, String> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {}", parent.display(), e))?;
            }
        }

        handle_legacy_db(db_path);

        let pool = Pool::new(db_path, pool_size as usize).map_err(|e| e.to_string())?;
        let fts = apply_schema(&pool).map_err(|e| e.to_string())?;

        let handle = Handle(Arc::new(Db {
            pool: Arc::new(pool),
            fts: AtomicBool::new(fts),
        }));

        let stats = handle
            .with(|c| Ok((count(c, "anime")?, count(c, "genres")?, count(c, "users")?)))
            .unwrap_or((0, 0, 0));
        log_info(&format!(
            "[db] {} | аниме: {} | жанры: {} | пользователи: {} | FTS5: {}",
            db_path.display(),
            stats.0,
            stats.1,
            stats.2,
            if fts { "да" } else { "нет (LIKE-режим)" }
        ));

        Ok(handle)
    }
}

fn count(conn: &Connection, table: &str) -> rusqlite::Result<i64> {
    conn.query_row(&format!("SELECT COUNT(*) FROM {}", table), [], |r| r.get(0))
}

/// The pre-2.0 schema used `anilist_id INTEGER PRIMARY KEY` and stored
/// source-only rows under a negative id borrowed from the same number space, so
/// two different sources could collide on one row. That data is a pure cache of
/// public APIs and is cheap to rebuild, so an old file is moved aside rather
/// than migrated.
fn handle_legacy_db(db_path: &Path) {
    if !Path::new(db_path).exists() {
        return;
    }

    let Ok(conn) = Connection::open(db_path) else {
        return;
    };
    let has_table: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='anime'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)
        .unwrap_or(false);
    if !has_table {
        return;
    }

    // v2 has a `uid` column; v1 keyed the table on `anilist_id`.
    let column_count = |name: &str| -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('anime') WHERE name = ?1",
            [name],
            |r| r.get(0),
        )
        .unwrap_or(0)
    };
    let is_legacy = column_count("anilist_id") > 0 && column_count("uid") == 0;
    drop(conn);

    if !is_legacy {
        return;
    }

    let stamp = now_ts();
    let target = format!("{}.legacy-{}", db_path.display(), stamp);
    log_warn(&format!(
        "[db] обнаружена старая схема БД, переношу её в {} (данные публичных API восстанавливаются автоматически)",
        target
    ));
    // SQLite keeps -wal and -shm siblings; move them too or the rename leaves a
    // corrupt database behind.
    for suffix in ["-wal", "-shm"] {
        let src = format!("{}{}", db_path.display(), suffix);
        if Path::new(&src).exists() {
            let _ = std::fs::rename(&src, format!("{}{}", target, suffix));
        }
    }
    if std::fs::rename(db_path, &target).is_err() {
        log_error("[db] не удалось переместить старую БД, удаляю её");
        let _ = std::fs::remove_file(db_path);
    }
}

const SCHEMA_VERSION: i64 = 3;

fn apply_schema(pool: &Pool) -> Result<bool, rusqlite::Error> {
    let conn = pool
        .get()
        .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
    apply_schema_on(&conn)
}

/// The schema, applied to an arbitrary connection.
///
/// Split out from [`apply_schema`] so tests can build a real catalogue in an
/// in-memory database and exercise the actual SQL rather than a hand-written
/// approximation of it: a fake schema in a test proves nothing about the real
/// one.
pub(crate) fn apply_schema_on(conn: &Connection) -> Result<bool, rusqlite::Error> {
    conn.execute_batch(
        r#"
        PRAGMA foreign_keys = ON;

        ------------------------------------------------------------------
        -- Catalogue
        ------------------------------------------------------------------
        -- `uid` is the primary key because ids from different sources live in
        -- different number spaces. v1 used an INTEGER primary key and encoded
        -- "not on AniList" as a negative id, which let a MAL entry and a
        -- Shikimori entry with the same number overwrite each other.
        -- uid format: "al:16498" (AniList) | "ks:12" (Kitsu) | "sh:34" (Shikimori)
        CREATE TABLE IF NOT EXISTS anime (
            uid                 TEXT PRIMARY KEY,
            anilist_id          INTEGER UNIQUE,
            kitsu_id            INTEGER UNIQUE,
            shikimori_id        INTEGER UNIQUE,
            mal_id              INTEGER,

            title_romaji        TEXT,
            title_english       TEXT,
            title_native        TEXT,
            title_russian       TEXT,
            -- Lowercased/trimmed title_romaji. Shikimori exposes only names, no
            -- external ids, so the join between the two sources is an exact
            -- match on this column rather than a fuzzy comparison at runtime.
            title_key           TEXT,
            -- Every other name we know about, JSON array of strings.
            alt_titles          TEXT,

            format              TEXT,
            status              TEXT,
            description         TEXT,
            description_ru      TEXT,
            duration            INTEGER,
            episodes            INTEGER,
            chapters            INTEGER,
            volumes             INTEGER,
            country_of_origin   TEXT,
            is_adult            INTEGER NOT NULL DEFAULT 0,
            is_licensed         INTEGER,
            -- 'ANIME' or 'MANGA'. Kept as text so the same table can hold both
            -- catalogues without a second schema; the API filters on it.
            media_type          TEXT NOT NULL DEFAULT 'ANIME',

            season              TEXT,
            season_year         INTEGER,
            start_date          TEXT,
            end_date            TEXT,
            start_year          INTEGER,
            start_month         INTEGER,
            start_day           INTEGER,
            end_year            INTEGER,
            end_month           INTEGER,
            end_day             INTEGER,

            -- Merged rating on a single 0..100 scale so the UI never has to
            -- reconcile AniList's 0..100 with a 0..10 source.
            score               INTEGER,
            score_source        TEXT,
            mean_score          INTEGER,
            popularity          INTEGER,
            favourites          INTEGER,
            trending            INTEGER,
            rating_count        INTEGER,

            cover_small         TEXT,
            cover_medium        TEXT,
            cover_large         TEXT,
            cover_color         TEXT,
            banner              TEXT,

            trailer_id          TEXT,
            trailer_site        TEXT,
            trailer_thumbnail   TEXT,

            genres_json         TEXT,
            tags_json           TEXT,
            studios_json        TEXT,
            producers_json      TEXT,
            licensors_json      TEXT,
            classifications_json TEXT,
            relations_json      TEXT,
            external_links_json TEXT,
            streaming_json      TEXT,
            recommendations_json TEXT,
            characters_json     TEXT,
            staff_json          TEXT,

            created_at          INTEGER,
            updated_at          INTEGER,
            anilist_synced_at   INTEGER,
            kitsu_synced_at     INTEGER,
            shikimori_synced_at INTEGER,
            genres_matched_at   INTEGER
        );

        CREATE INDEX IF NOT EXISTS idx_anime_mal         ON anime(mal_id);
        CREATE INDEX IF NOT EXISTS idx_anime_romaji      ON anime(title_romaji);
        CREATE INDEX IF NOT EXISTS idx_anime_titlekey    ON anime(title_key);
        CREATE INDEX IF NOT EXISTS idx_anime_russian     ON anime(title_russian);
        CREATE INDEX IF NOT EXISTS idx_anime_year        ON anime(start_year);
        CREATE INDEX IF NOT EXISTS idx_anime_score       ON anime(score DESC, popularity DESC);
        CREATE INDEX IF NOT EXISTS idx_anime_popularity  ON anime(popularity DESC, anilist_id ASC);
        CREATE INDEX IF NOT EXISTS idx_anime_updated     ON anime(updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_anime_format      ON anime(format);
        CREATE INDEX IF NOT EXISTS idx_anime_status      ON anime(status);
        CREATE INDEX IF NOT EXISTS idx_anime_season      ON anime(season, season_year);
        CREATE INDEX IF NOT EXISTS idx_anime_country     ON anime(country_of_origin);
        CREATE INDEX IF NOT EXISTS idx_anime_adult       ON anime(is_adult, score DESC);
        CREATE INDEX IF NOT EXISTS idx_anime_favourites  ON anime(favourites DESC);
        CREATE INDEX IF NOT EXISTS idx_anime_trending    ON anime(trending DESC);
        CREATE INDEX IF NOT EXISTS idx_anime_episodes    ON anime(episodes DESC);
        CREATE INDEX IF NOT EXISTS idx_anime_media        ON anime(media_type, popularity DESC);
        -- Partial index: the "has a Russian title" filter is common and the
        -- predicate is selective, so this stays small.
        CREATE INDEX IF NOT EXISTS idx_anime_ru_present  ON anime(uid)
            WHERE title_russian IS NOT NULL AND title_russian <> '';

        ------------------------------------------------------------------
        -- Genres
        ------------------------------------------------------------------
        -- `slug` is the lowercased name and carries the uniqueness. v1 put
        -- UNIQUE on name_en and then looked rows up with LOWER(name_en), which
        -- both wasted the index and could still violate the constraint.
        CREATE TABLE IF NOT EXISTS genres (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            slug        TEXT NOT NULL UNIQUE,
            name_en     TEXT NOT NULL,
            name_ru     TEXT,
            category    TEXT,
            created_at  INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_genres_category ON genres(category, name_en);
        CREATE INDEX IF NOT EXISTS idx_genres_ru       ON genres(name_ru);

        CREATE TABLE IF NOT EXISTS anime_genres (
            uid        TEXT NOT NULL,
            genre_id   INTEGER NOT NULL,
            source     TEXT,
            PRIMARY KEY (uid, genre_id)
        );
        CREATE INDEX IF NOT EXISTS idx_ag_genre ON anime_genres(genre_id);
        CREATE INDEX IF NOT EXISTS idx_ag_uid   ON anime_genres(uid);

        ------------------------------------------------------------------
        -- Accounts
        ------------------------------------------------------------------
        CREATE TABLE IF NOT EXISTS users (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            username      TEXT NOT NULL,
            username_key  TEXT NOT NULL UNIQUE,
            email         TEXT,
            email_key     TEXT UNIQUE,
            password_hash TEXT NOT NULL,
            created_at    INTEGER NOT NULL,
            last_login_at INTEGER
        );

        -- Only the SHA-256 of the bearer token is stored, so a database leak
        -- does not hand out working sessions.
        CREATE TABLE IF NOT EXISTS auth_tokens (
            token_hash   TEXT PRIMARY KEY,
            user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            created_at   INTEGER NOT NULL,
            expires_at   INTEGER NOT NULL,
            last_used_at INTEGER,
            user_agent   TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_tokens_user   ON auth_tokens(user_id);
        CREATE INDEX IF NOT EXISTS idx_tokens_expiry ON auth_tokens(expires_at);

        ------------------------------------------------------------------
        -- Watchlist
        ------------------------------------------------------------------
        CREATE TABLE IF NOT EXISTS favorites (
            user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            uid        TEXT NOT NULL,
            status     TEXT NOT NULL DEFAULT 'planned',
            is_favorite INTEGER NOT NULL DEFAULT 0,
            score      INTEGER,
            progress   INTEGER,
            episodes   INTEGER,
            notes      TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (user_id, uid)
        );
        CREATE INDEX IF NOT EXISTS idx_fav_user    ON favorites(user_id, status, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_fav_fav     ON favorites(user_id, is_favorite, updated_at DESC);

        ------------------------------------------------------------------
        -- HTML page collector
        ------------------------------------------------------------------
        -- One row per page identity. `content_hash` is what tells a re-visit
        -- from a change: the fetch time moves on both, but only a change is
        -- allowed to rewrite the search index.
        CREATE TABLE IF NOT EXISTS web_pages (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            url           TEXT NOT NULL UNIQUE,
            host          TEXT NOT NULL,
            depth         INTEGER NOT NULL DEFAULT 0,
            title         TEXT,
            description   TEXT,
            lang          TEXT,
            canonical     TEXT,
            headings      TEXT NOT NULL DEFAULT '[]',
            text          TEXT,
            links         TEXT NOT NULL DEFAULT '[]',
            images        TEXT NOT NULL DEFAULT '[]',
            status_code   INTEGER NOT NULL DEFAULT 200,
            content_hash  TEXT NOT NULL,
            etag          TEXT,
            error         TEXT,
            fetched_at    INTEGER NOT NULL,
            created_at    INTEGER NOT NULL,
            updated_at    INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_web_pages_host ON web_pages(host, fetched_at DESC);
        CREATE INDEX IF NOT EXISTS idx_web_pages_hash ON web_pages(content_hash);

        -- A pending URL and a saved page are different things: a failed fetch
        -- stays in the queue with a higher attempt count, while a saved page
        -- is only revisited when a link points at it again.
        CREATE TABLE IF NOT EXISTS web_page_queue (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            url         TEXT NOT NULL UNIQUE,
            depth       INTEGER NOT NULL DEFAULT 0,
            attempts    INTEGER NOT NULL DEFAULT 0,
            last_error  TEXT,
            created_at  INTEGER NOT NULL,
            picked_at   INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_web_page_queue_claim
            ON web_page_queue(picked_at, id);

        ------------------------------------------------------------------
        -- Sync bookkeeping
        ------------------------------------------------------------------
        CREATE TABLE IF NOT EXISTS sync_state (
            source      TEXT NOT NULL,
            task        TEXT NOT NULL,
            last_page   INTEGER NOT NULL DEFAULT 0,
            total_saved INTEGER NOT NULL DEFAULT 0,
            finished    INTEGER NOT NULL DEFAULT 0,
            last_error  TEXT,
            started_at  INTEGER,
            ended_at    INTEGER,
            updated_at  INTEGER NOT NULL,
            PRIMARY KEY (source, task)
        );
        "#,
    )?;

    // FTS5 is optional at build time, so the index is created in a second step
    // and the result is remembered.
    let fts = create_fts(conn).unwrap_or_else(|e| {
        log_warn(&format!(
            "[db] FTS5 недоступен ({}), поиск переключён на LIKE-сканы",
            e
        ));
        false
    });

    // v2->v3: catalogue grew a media_type column so manga can live in the same
    // table. Existing rows are anime by definition; the default keeps them.
    let has_media: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('anime') WHERE name = 'media_type'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_media == 0 {
        conn.execute_batch(
            "ALTER TABLE anime ADD COLUMN media_type TEXT NOT NULL DEFAULT 'ANIME';",
        )?;
    }

    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;

    if fts {
        let indexed: i64 = conn
            .query_row("SELECT COUNT(*) FROM anime_fts", [], |r| r.get(0))
            .unwrap_or(0);
        let total = count(conn, "anime")?;
        if indexed != total {
            log_info(&format!(
                "[db] пересобираю поисковый индекс ({} из {} записей)",
                indexed, total
            ));
            if let Err(e) = rebuild_fts(conn) {
                log_error(&format!("[db] индекс поиска не пересобран: {}", e));
            }
        }
        let page_indexed: i64 = conn
            .query_row("SELECT COUNT(*) FROM web_pages_fts", [], |r| r.get(0))
            .unwrap_or(0);
        let page_total = count(conn, "web_pages")?;
        if page_indexed != page_total {
            if let Err(e) = rebuild_page_fts(conn) {
                log_error(&format!("[db] индекс страниц не пересобран: {}", e));
            }
        }
    }

    Ok(fts)
}

fn create_fts(conn: &Connection) -> Result<bool, rusqlite::Error> {
    // A plain (non-contentless) table keeps `rebuild` available and keeps the
    // rowid mapping trivial. `unicode61` folds case for every script, which is
    // what makes Cyrillic search work — plain LIKE only folds ASCII.
    match conn.execute_batch(
        r#"
        CREATE VIRTUAL TABLE IF NOT EXISTS anime_fts USING fts5(
            uid UNINDEXED,
            title_romaji,
            title_english,
            title_native,
            title_russian,
            alt_titles,
            tokenize = "unicode61 remove_diacritics 2"
        );
        -- The page index is rebuilt from `web_pages` on every write, so it is a
        -- plain FTS table whose rowid is the page id rather than an external
        -- content table with triggers: a failed write cannot leave the two out
        -- of step, and the rebuild below can always repair a crash.
        CREATE VIRTUAL TABLE IF NOT EXISTS web_pages_fts USING fts5(
            url UNINDEXED,
            title,
            description,
            text,
            tokenize = "unicode61 remove_diacritics 2"
        );
        "#,
    ) {
        Ok(()) => Ok(true),
        Err(_) => Ok(false),
    }
}

/// Rebuilds the whole search index from `anime`. Called after a source sync
/// finishes rather than per row: triggers would multiply the cost of the
/// upsert-heavy loaders for no benefit.
pub fn rebuild_fts(conn: &Connection) -> Result<usize, rusqlite::Error> {
    conn.execute("DELETE FROM anime_fts", [])?;
    let n = conn.execute(
        "INSERT INTO anime_fts (uid, title_romaji, title_english, title_native, title_russian, alt_titles)
         SELECT uid, COALESCE(title_romaji,''), COALESCE(title_english,''),
                COALESCE(title_native,''), COALESCE(title_russian,''), COALESCE(alt_titles,'')
         FROM anime",
        [],
    )?;
    Ok(n)
}

/// Rebuilds the page search index from `web_pages`.
///
/// Called after a page changes (not on every fetch) and on boot, so an index
/// left half-written by a crash heals itself before the first request.
pub fn rebuild_page_fts(conn: &Connection) -> Result<usize, rusqlite::Error> {
    conn.execute("DELETE FROM web_pages_fts", [])?;
    let n = conn.execute(
        "INSERT INTO web_pages_fts (rowid, url, title, description, text)
         SELECT id, url, COALESCE(title,''), COALESCE(description,''), COALESCE(text,'')
         FROM web_pages",
        [],
    )?;
    Ok(n)
}

// ==================================================================
// sync_state
// ==================================================================

pub struct Checkpoint {
    pub last_page: i64,
    pub total_saved: i64,
    pub finished: bool,
}

pub fn get_checkpoint(conn: &Connection, source: &str, task: &str) -> Checkpoint {
    conn.query_row(
        "SELECT last_page, total_saved, finished FROM sync_state WHERE source = ?1 AND task = ?2",
        rusqlite::params![source, task],
        |r| {
            Ok(Checkpoint {
                last_page: r.get(0)?,
                total_saved: r.get(1)?,
                finished: r.get::<_, i64>(2)? != 0,
            })
        },
    )
    .unwrap_or(Checkpoint {
        last_page: 0,
        total_saved: 0,
        finished: false,
    })
}

pub fn save_checkpoint(
    conn: &Connection,
    source: &str,
    task: &str,
    last_page: i64,
    total_saved: i64,
    finished: bool,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO sync_state (source, task, last_page, total_saved, finished, updated_at, ended_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, CASE WHEN ?5 = 1 THEN ?6 ELSE NULL END)
         ON CONFLICT(source, task) DO UPDATE SET
            last_page   = excluded.last_page,
            total_saved = excluded.total_saved,
            finished    = excluded.finished,
            last_error  = NULL,
            updated_at  = excluded.updated_at,
            ended_at    = excluded.ended_at",
        rusqlite::params![source, task, last_page, total_saved, if finished { 1 } else { 0 }, now_ts()],
    )?;
    Ok(())
}

pub fn mark_started(conn: &Connection, source: &str) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO sync_state (source, task, started_at, updated_at)
         VALUES (?1, 'run', ?2, ?2)
         ON CONFLICT(source, task) DO UPDATE SET
            started_at = excluded.started_at,
            updated_at = excluded.updated_at",
        rusqlite::params![source, now_ts()],
    )?;
    Ok(())
}

pub fn mark_error(conn: &Connection, source: &str, task: &str, err: &str) {
    let short: String = err.chars().take(400).collect();
    if let Err(e) = conn.execute(
        "INSERT INTO sync_state (source, task, last_error, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(source, task) DO UPDATE SET
            last_error = excluded.last_error,
            updated_at = excluded.updated_at",
        rusqlite::params![source, task, short, now_ts()],
    ) {
        log_error(&format!("[sync] не удалось записать ошибку: {}", e));
    }
}

/// Records that the open tasks of a pass will not be finished by it.
///
/// `finished = 0` is the whole test: a pass that got to the end left nothing
/// open, and anything still open was either interrupted or abandoned. Returns
/// how many rows it marked, so a caller can say "nothing to report" without a
/// second query.
pub fn mark_interrupted(conn: &Connection, reason: &str) -> Result<usize, rusqlite::Error> {
    let short: String = reason.chars().take(400).collect();
    conn.execute(
        "UPDATE sync_state SET last_error = ?1, updated_at = ?2
         WHERE finished = 0 AND last_error IS NOT 'процесс был перезапущен'",
        rusqlite::params![short, now_ts()],
    )
}

/// Forgets that any task ever finished, so the next pass starts from page one
/// of every sort again.
///
/// A checkpoint is a resume point, and that is exactly what a refresh must not
/// keep: left as it is, a finished task is skipped and the "refresh" walks
/// straight to the end of the catalogue without asking the sources a single
/// question. `last_page` is rewound for the same reason — with `finished` clear
/// and the page counter at 1800, a loader would resume at 1801 and import
/// nothing.
///
/// The `run` rows are left alone: they only record when a source was last
/// entered, and `mark_started` overwrites them anyway.
///
/// Returns the number of tasks reopened.
pub fn rewind(conn: &Connection) -> Result<usize, rusqlite::Error> {
    let now = now_ts();
    conn.execute(
        "UPDATE sync_state
            SET finished = 0,
                last_page = 0,
                total_saved = 0,
                last_error = NULL,
                ended_at = NULL,
                updated_at = ?1
          WHERE task <> 'run'",
        rusqlite::params![now],
    )
}

// ==================================================================
// Tests
// ==================================================================

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use rusqlite::Connection;

    /// A fully migrated in-memory catalogue.
    ///
    /// Every test in the crate that needs the database goes through here, so
    /// the SQL under test is the same SQL production runs — a fixture written
    /// by hand would drift from the migrations on the first column change and
    /// keep passing while the real thing broke.
    pub(crate) fn conn() -> Connection {
        let c = Connection::open_in_memory().expect("in-memory sqlite");
        apply_schema_on(&c).expect("schema");
        c
    }

    /// Inserts one minimal catalogue row. Returns its uid.
    pub(crate) fn insert_anime(conn: &Connection, uid: &str, title_romaji: Option<&str>) {
        conn.execute(
            "INSERT INTO anime (uid, title_romaji, title_key, is_adult, created_at, updated_at)
             VALUES (?1, ?2, ?3, 0, 1, 1)",
            rusqlite::params![
                uid,
                title_romaji,
                title_romaji.map(crate::loader::title_key)
            ],
        )
        .expect("insert anime");
    }

    /// A file-backed catalogue behind a real [`Handle`], for the code that only
    /// accepts a handle: the auth endpoints, the watchlist and the handlers.
    ///
    /// SQLite gives every `:memory:` connection its own private database, so a
    /// pool of them would see `no such table: users`. A file per test is the
    /// only way to get the same object a running server holds.
    pub(crate) struct TestDb {
        pub handle: Handle,
        path: std::path::PathBuf,
    }

    impl TestDb {
        pub(crate) fn conn(&self) -> pool::PooledConn<'_> {
            self.handle.conn().expect("connection from the pool")
        }
    }

    impl Drop for TestDb {
        fn drop(&mut self) {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{}", self.path.display(), suffix));
            }
        }
    }

    pub(crate) fn test_db() -> TestDb {
        use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let path = std::env::temp_dir().join(format!("anime-db-test-{}-{}.db", std::process::id(), n));
        TestDb {
            handle: Db::open(&path, 2).unwrap_or_else(|e| panic!("Db::open: {}", e)),
            path,
        }
    }

    /// A loader context over a throwaway catalogue, for the code paths that
    /// take a `Ctx` but are not supposed to reach a source.
    ///
    /// The `TestDb` is deliberately leaked: the pool inside the handle still
    /// has the file open, and on Windows that keeps the temporary file from
    /// being removed at all.
    pub(crate) fn test_ctx() -> crate::loader::Ctx {
        let db = test_db();
        let handle = db.handle.clone();
        std::mem::forget(db);
        let cfg = std::sync::Arc::new(crate::config::Config::from_env());
        let sources = std::sync::Arc::new(
            crate::sources::Sources::new(&cfg).unwrap_or_else(|e| panic!("Sources: {}", e)),
        );
        crate::loader::Ctx { db: handle, sources, cfg }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{conn, insert_anime};
    use super::*;

    // ---------------------------------------------------------- checkpoints

    #[test]
    fn checkpoint_defaults_to_the_start_for_an_unknown_task() {
        // Loaders read this before every pass; a missing row must read as
        // "page 0, nothing saved, not finished" rather than error out.
        let c = conn();
        let cp = get_checkpoint(&c, "anilist", "sort:POPULARITY_DESC");
        assert_eq!(cp.last_page, 0);
        assert_eq!(cp.total_saved, 0);
        assert!(!cp.finished);
    }

    #[test]
    fn checkpoint_round_trips_through_save() {
        let c = conn();
        save_checkpoint(&c, "anilist", "sort:ID", 7, 350, false).unwrap();
        let cp = get_checkpoint(&c, "anilist", "sort:ID");
        assert_eq!((cp.last_page, cp.total_saved, cp.finished), (7, 350, false));
    }

    #[test]
    fn checkpoint_is_upserted_per_task_not_per_source() {
        let c = conn();
        save_checkpoint(&c, "anilist", "sort:ID", 3, 150, true).unwrap();
        save_checkpoint(&c, "anilist", "sort:SCORE_DESC", 1, 50, false).unwrap();
        assert!(get_checkpoint(&c, "anilist", "sort:ID").finished);
        assert_eq!(get_checkpoint(&c, "anilist", "sort:SCORE_DESC").last_page, 1);
        assert!(!get_checkpoint(&c, "anilist", "sort:TRENDING_DESC").finished);
    }

    #[test]
    fn saving_a_checkpoint_clears_a_previous_error() {
        // A task that is progressing again must not keep showing the error from
        // the attempt before it, or the progress page stays red forever.
        let c = conn();
        mark_error(&c, "kitsu", "sort:ID", "HTTP 500");
        assert_eq!(
            c.query_row(
                "SELECT last_error FROM sync_state WHERE source = 'kitsu' AND task = 'sort:ID'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "HTTP 500"
        );
        save_checkpoint(&c, "kitsu", "sort:ID", 2, 20, false).unwrap();
        let err: Option<String> = c
            .query_row(
                "SELECT last_error FROM sync_state WHERE source = 'kitsu' AND task = 'sort:ID'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(err.is_none());
    }

    #[test]
    fn mark_error_truncates_a_huge_message() {
        // Upstream error strings embed response bodies; the column must not
        // grow without bound and the UI must not receive a megabyte of HTML.
        let c = conn();
        let huge = "e".repeat(5_000);
        mark_error(&c, "shikimori", "order:rating", &huge);
        let stored: String = c
            .query_row(
                "SELECT last_error FROM sync_state WHERE source = 'shikimori'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored.chars().count(), 400);
    }

    #[test]
    fn mark_error_creates_the_row_when_the_task_is_new() {
        let c = conn();
        mark_error(&c, "anilist", "sort:TITLE_ROMAJI", "boom");
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM sync_state", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn mark_started_is_idempotent() {
        let c = conn();
        mark_started(&c, "anilist").unwrap();
        mark_started(&c, "anilist").unwrap();
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM sync_state WHERE task = 'run'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(n, 1);
    }

    // --------------------------------------------------------------- fts

    #[test]
    fn rebuild_fts_indexes_every_title_variant() {
        let c = conn();
        insert_anime(&c, "al:1", Some("Shingeki no Kyojin"));
        c.execute(
            "UPDATE anime SET title_russian = 'Атака Титанов' WHERE uid = 'al:1'",
            [],
        )
        .unwrap();
        assert_eq!(rebuild_fts(&c).unwrap(), 1);

        // The whole point of unicode61: a Cyrillic query must find a title that
        // plain LIKE could never match, because LIKE folds ASCII only.
        let hit: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM anime_fts WHERE anime_fts MATCH '\"атака\"*'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hit, 1);
    }

    #[test]
    fn rebuild_fts_replaces_instead_of_duplicating() {
        let c = conn();
        insert_anime(&c, "al:1", Some("One"));
        rebuild_fts(&c).unwrap();
        rebuild_fts(&c).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM anime_fts", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn fts_misses_titles_that_have_no_text_at_all() {
        // A row with every title NULL must still be indexed (or at least not
        // break the rebuild) — rows like that exist for id-only imports.
        let c = conn();
        insert_anime(&c, "sh:7", None);
        assert_eq!(rebuild_fts(&c).unwrap(), 1);
    }

    // ------------------------------------------------------------- schema

    #[test]
    fn schema_is_idempotent() {
        // `Db::open` is called once per process, but a second process on the
        // same file must not fail: every statement is IF NOT EXISTS.
        let c = conn();
        apply_schema_on(&c).expect("second apply");
        let v: i64 = c.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
    }

    #[test]
    fn schema_keeps_unicode_slugs_unique() {
        // The unique index on `genres.slug` is what makes genre matching
        // idempotent, so two different labels that normalise to one slug must
        // collapse rather than raise.
        let c = conn();
        c.execute(
            "INSERT INTO genres (slug, name_en, created_at) VALUES ('action', 'Action', 1)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO genres (slug, name_en, created_at)
             VALUES ('action', 'ACTION', 1)
             ON CONFLICT(slug) DO UPDATE SET name_en = excluded.name_en",
            [],
        )
        .unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM genres", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn count_reads_an_arbitrary_table() {
        let c = conn();
        assert_eq!(count(&c, "anime").unwrap(), 0);
        insert_anime(&c, "al:1", Some("One"));
        insert_anime(&c, "al:2", Some("Two"));
        assert_eq!(count(&c, "anime").unwrap(), 2);
    }

    #[test]
    fn anime_ids_from_different_sources_cannot_collide() {
        // The whole reason the primary key is a text uid: v1 used a signed
        // integer and a Kitsu-only row could land on the number an AniList row
        // already used.
        let c = conn();
        c.execute(
            "INSERT INTO anime (uid, anilist_id, created_at) VALUES ('al:1', 1, 1)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO anime (uid, kitsu_id, created_at) VALUES ('ks:1', 1, 1)",
            [],
        )
        .unwrap();
        assert_eq!(count(&c, "anime").unwrap(), 2);
    }

    #[test]
    fn the_same_anilist_id_cannot_be_stored_twice() {
        let c = conn();
        c.execute(
            "INSERT INTO anime (uid, anilist_id, created_at) VALUES ('al:1', 42, 1)",
            [],
        )
        .unwrap();
        let second = c.execute(
            "INSERT INTO anime (uid, anilist_id, created_at) VALUES ('al:2', 42, 1)",
            [],
        );
        assert!(second.is_err(), "anilist_id is UNIQUE by design");
    }

    // ------------------------------------------------- legacy schema swap

    /// The v1 shape: an `anime` table keyed on a signed integer, no `uid`.
    fn write_legacy_db(path: &Path) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(
            "CREATE TABLE anime (
                anilist_id INTEGER PRIMARY KEY,
                title      TEXT,
                is_adult   INTEGER
             );
             INSERT INTO anime (anilist_id, title) VALUES (1, 'Cowboy Bebop'), (-2, 'Kitsu only');",
        )
        .unwrap();
    }

    #[test]
    fn a_v1_database_is_moved_aside_instead_of_migrated() {
        // The old data is a cache of public APIs and is cheap to rebuild, so it
        // is renamed rather than converted; the process then starts on an empty
        // v2 file instead of guessing at a conversion.
        let dir = std::env::temp_dir();
        let prefix = format!("anime-legacy-{}-", std::process::id());
        // Drop anything a previous run of this test left behind, so the
        // assertion below counts only what this run produced.
        for e in std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()) {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with(&prefix) {
                let _ = std::fs::remove_file(e.path());
            }
        }

        let path = dir.join(format!("{}x.db", prefix));
        write_legacy_db(&path);

        handle_legacy_db(&path);

        assert!(!path.exists(), "старый файл должен быть убран с места");
        let moved: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with(&prefix) && n.contains(".legacy-"))
            .collect();
        assert_eq!(moved.len(), 1, "перенесённый файл: {:?}", moved);
        // The content survives, which is the point of moving rather than
        // dropping: a human can still look at it.
        let c = Connection::open(dir.join(&moved[0])).unwrap();
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM anime", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
        drop(c);

        let _ = std::fs::remove_file(dir.join(&moved[0]));
    }

    #[test]
    fn a_v2_database_is_left_exactly_where_it_is() {
        // This is the one that would be catastrophic to get wrong: the routine
        // runs before every boot on the live file. The file is made by the
        // production path (`Db::open`), so the test cannot drift from the real
        // schema — a hand-written copy would prove nothing about it.
        let path = std::env::temp_dir().join(format!("anime-v2-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let handle = Db::open(&path, 1).expect("Db::open creates a v2 file");
        handle
            .with(|c| {
                c.execute(
                    "INSERT INTO anime (uid, anilist_id, title_romaji, created_at) VALUES ('al:1', 1, 'X', 1)",
                    [],
                )
            })
            .unwrap();
        drop(handle);

        handle_legacy_db(&path);

        assert!(path.exists(), "файл v2 обязан остаться на месте");
        let leftovers: Vec<String> = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("anime-v2-") && n.contains(".legacy-"))
            .collect();
        assert!(leftovers.is_empty(), "файл v2 не должны трогать: {:?}", leftovers);

        let c = Connection::open(&path).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM anime", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "данные на месте");
        drop(c);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        // Called before the file exists on a first boot.
        handle_legacy_db(Path::new("data/definitely-not-here.db"));
    }

    #[test]
    fn a_file_that_is_not_a_database_is_not_moved() {
        // A truncated or foreign file has no `anime` table, so it is left for
        // `apply_schema` to deal with; renaming it would hide a real problem.
        let path = std::env::temp_dir().join(format!("anime-junk-{}.db", std::process::id()));
        std::fs::write(&path, b"not a database at all").unwrap();
        handle_legacy_db(&path);
        assert!(path.exists());
        let _ = std::fs::remove_file(&path);
    }
}
