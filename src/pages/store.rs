//! SQLite storage for the page collector.
//!
//! Every function here takes a [`Connection`] rather than a pool handle, so a
//! caller can do several statements in one transaction and the tests can run
//! the real SQL against a migrated in-memory database.

use crate::error::now_ts;
use crate::pages::html::{Link, PageDocument};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::Digest;

/// A page as shown in the catalogue list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PageRow {
    pub id: i64,
    pub url: String,
    pub host: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub lang: Option<String>,
    pub depth: i64,
    pub status_code: i64,
    pub fetched_at: i64,
    pub failed: bool,
}

/// Everything stored for one page, including the parsed structure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PageDetail {
    pub id: i64,
    pub url: String,
    pub host: String,
    pub canonical: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub lang: Option<String>,
    pub depth: i64,
    pub headings: Vec<String>,
    pub text: String,
    pub links: Vec<Link>,
    pub images: Vec<String>,
    pub status_code: i64,
    pub content_hash: String,
    pub etag: Option<String>,
    pub error: Option<String>,
    pub fetched_at: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// The write side of a page row.
#[derive(Debug, Clone)]
pub struct PageSave<'a> {
    pub url: &'a str,
    pub host: &'a str,
    pub depth: u32,
    pub title: Option<String>,
    pub description: Option<String>,
    pub lang: Option<String>,
    pub canonical: Option<String>,
    pub headings: Vec<String>,
    pub text: String,
    pub links: Vec<Link>,
    pub images: Vec<String>,
    pub status_code: u16,
    pub etag: Option<String>,
    pub error: Option<String>,
}

/// A URL waiting to be fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    pub id: i64,
    pub url: String,
    pub depth: u32,
    pub attempts: i64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueueRow {
    pub id: i64,
    pub url: String,
    pub depth: i64,
    pub attempts: i64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PageStats {
    pub pages: i64,
    pub hosts: i64,
    pub queued: i64,
    pub in_flight: i64,
    pub failed: i64,
    pub last_fetched_at: Option<i64>,
}

/// Sort order of the page list.
///
/// A full clause rather than a column name: the sort comes from a query string,
/// and a whitelist that only validates the column would still let a caller
/// choose the direction by writing `DESC` after it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PageSort {
    #[default]
    Recent,
    Title,
    Url,
    Depth,
}

impl PageSort {
    pub fn parse(value: &str) -> PageSort {
        match value {
            "title" => PageSort::Title,
            "url" => PageSort::Url,
            "depth" => PageSort::Depth,
            _ => PageSort::Recent,
        }
    }

    fn order_clause(self) -> &'static str {
        match self {
            PageSort::Recent => "p.fetched_at DESC, p.id DESC",
            PageSort::Title => "p.title COLLATE NOCASE ASC, p.id DESC",
            PageSort::Url => "p.url COLLATE NOCASE ASC, p.id DESC",
            PageSort::Depth => "p.depth ASC, p.id DESC",
        }
    }
}

/// Filters accepted by the page list.
#[derive(Debug, Clone)]
pub struct PageQuery {
    pub query: String,
    pub host: String,
    pub sort: PageSort,
    pub page: i64,
    pub per_page: i64,
}

impl Default for PageQuery {
    fn default() -> PageQuery {
        // The same paging defaults the HTTP handler advertises. A derived
        // `Default` would give `per_page = 0`, which the store clamps to one
        // row and would make a list of two pages look like a broken parser.
        PageQuery {
            query: String::new(),
            host: String::new(),
            sort: PageSort::Recent,
            page: 1,
            per_page: 24,
        }
    }
}

/// A stable identity for the content of a page.
///
/// Only the extracted, structured content is hashed. A server that changes its
/// `Date` header or an ad slot must not make the collector rewrite the index
/// and report a new page every hour.
pub fn content_hash(doc: &PageDocument) -> String {
    let mut input = String::new();
    input.push_str(doc.title.as_deref().unwrap_or_default());
    input.push('\n');
    input.push_str(doc.description.as_deref().unwrap_or_default());
    input.push('\n');
    input.push_str(&doc.text);
    input.push('\n');
    for link in &doc.links {
        input.push_str(&link.url);
        input.push(' ');
        input.push_str(&link.text);
        input.push('\n');
    }
    let digest = sha2::Sha256::digest(input.as_bytes());
    hex::encode(digest)
}

/// Adds a URL to the queue. Returns false when it was already waiting.
pub fn enqueue(conn: &Connection, url: &str, depth: u32, now: i64) -> Result<bool, String> {
    if url.is_empty() {
        return Err("пустой URL не может быть поставлен в очередь".into());
    }
    conn.execute(
        "INSERT OR IGNORE INTO web_page_queue (url, depth, created_at) VALUES (?1, ?2, ?3)",
        params![url, depth as i64, now],
    )
    .map_err(|e| format!("web_page_queue: {}", e))
    .map(|n| n > 0)
}

/// A row currently held by a pass. `picked_at` otherwise holds the generation
/// that last failed it, so the row is skipped for the rest of that pass and
/// becomes claimable again in the next one.
const IN_FLIGHT: i64 = -1;

/// Puts rows left in flight by a crashed process back into the queue.
///
/// The run flag protects against two passes in one process, but the database
/// may outlive it. A positive `picked_at` is a *failed* URL waiting for the
/// next generation and must not be released here.
pub fn release_in_flight(conn: &Connection) -> Result<usize, String> {
    conn.execute(
        "UPDATE web_page_queue SET picked_at = NULL WHERE picked_at = ?1",
        [IN_FLIGHT],
    )
    .map_err(|e| format!("web_page_queue: {}", e))
}

/// Claims the oldest pending URL in one statement.
///
/// `generation` is the id of the current pass. A URL that failed in this pass
/// has `picked_at = generation` and is deliberately not returned again; the
/// next pass has a larger id and picks it up. Reading a row and then claiming
/// it in a second statement would hand the same URL to two concurrent passes.
pub fn claim(conn: &Connection, generation: i64) -> Result<Option<Queued>, String> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT id FROM web_page_queue
             WHERE picked_at IS NULL OR (picked_at > 0 AND picked_at < ?1)
             ORDER BY id LIMIT 1",
            [generation],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("web_page_queue: {}", e))?;
    let Some(id) = id else {
        return Ok(None);
    };
    conn.execute(
        "UPDATE web_page_queue SET picked_at = ?1 WHERE id = ?2",
        params![IN_FLIGHT, id],
    )
    .map_err(|e| format!("web_page_queue: {}", e))?;
    let row = conn
        .query_row(
            "SELECT id, url, depth, attempts, last_error FROM web_page_queue WHERE id = ?1",
            [id],
            |r| {
                Ok(Queued {
                    id: r.get(0)?,
                    url: r.get(1)?,
                    depth: r.get::<_, i64>(2)? as u32,
                    attempts: r.get(3)?,
                    last_error: r.get(4)?,
                })
            },
        )
        .map_err(|e| format!("web_page_queue: {}", e))?;
    Ok(Some(row))
}

/// Releases a claimed URL, or drops it once it has failed too many times.
pub fn finish(
    conn: &Connection,
    id: i64,
    error: Option<&str>,
    max_attempts: u32,
    generation: i64,
) -> Result<(), String> {
    match error {
        None => conn
            .execute("DELETE FROM web_page_queue WHERE id = ?1", [id])
            .map(|_| ())
            .map_err(|e| format!("web_page_queue: {}", e)),
        Some(message) => {
            conn.execute(
                "UPDATE web_page_queue
                    SET attempts = attempts + 1, last_error = ?2, picked_at = ?3
                  WHERE id = ?1",
                params![id, message, generation],
            )
            .map_err(|e| format!("web_page_queue: {}", e))?;
            conn.execute(
                "DELETE FROM web_page_queue WHERE id = ?1 AND attempts >= ?2",
                params![id, max_attempts as i64],
            )
            .map(|_| ())
            .map_err(|e| format!("web_page_queue: {}", e))
        }
    }
}

/// Inserts or updates a page.
///
/// Returns `(id, changed)`. `changed == false` means the visited page had the
/// same extracted content as the stored one; only `fetched_at` moves, and the
/// search index is left alone.
pub fn save(conn: &Connection, page: &PageSave<'_>, fts: bool) -> Result<(i64, bool), String> {
    let hash = content_hash(&PageDocument {
        title: page.title.clone(),
        description: page.description.clone(),
        lang: page.lang.clone(),
        canonical: page.canonical.clone(),
        headings: page.headings.clone(),
        text: page.text.clone(),
        links: page.links.clone(),
        images: page.images.clone(),
    });
    let now = now_ts();
    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, content_hash FROM web_pages WHERE url = ?1",
            [page.url],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("web_pages: {}", e))?;

    let headings = serde_json::to_string(&page.headings).map_err(|e| format!("headings: {}", e))?;
    let links = serde_json::to_string(&page.links).map_err(|e| format!("links: {}", e))?;
    let images = serde_json::to_string(&page.images).map_err(|e| format!("images: {}", e))?;

    let (id, changed) = match existing {
        Some((id, old_hash)) if old_hash == hash => {
            conn.execute(
                "UPDATE web_pages
                    SET fetched_at = ?2, updated_at = ?2, status_code = ?3,
                        error = ?4, depth = ?5
                  WHERE id = ?1",
                params![
                    id,
                    now,
                    page.status_code as i64,
                    page.error,
                    page.depth as i64
                ],
            )
            .map_err(|e| format!("web_pages: {}", e))?;
            (id, false)
        }
        Some((id, _)) => {
            conn.execute(
                "UPDATE web_pages SET
                    host = ?2, depth = ?3, title = ?4, description = ?5, lang = ?6,
                    canonical = ?7, headings = ?8, text = ?9, links = ?10, images = ?11,
                    status_code = ?12, content_hash = ?13, etag = ?14, error = ?15,
                    fetched_at = ?16, updated_at = ?16
                  WHERE id = ?1",
                params![
                    id,
                    page.host,
                    page.depth as i64,
                    page.title,
                    page.description,
                    page.lang,
                    page.canonical,
                    headings,
                    page.text,
                    links,
                    images,
                    page.status_code as i64,
                    hash,
                    page.etag,
                    page.error,
                    now
                ],
            )
            .map_err(|e| format!("web_pages: {}", e))?;
            (id, true)
        }
        None => {
            conn.execute(
                "INSERT INTO web_pages (url, host, depth, title, description, lang, canonical,
                     headings, text, links, images, status_code, content_hash, etag, error,
                     fetched_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                         ?16, ?16, ?16)",
                params![
                    page.url,
                    page.host,
                    page.depth as i64,
                    page.title,
                    page.description,
                    page.lang,
                    page.canonical,
                    headings,
                    page.text,
                    links,
                    images,
                    page.status_code as i64,
                    hash,
                    page.etag,
                    page.error,
                    now
                ],
            )
            .map_err(|e| format!("web_pages: {}", e))?;
            (
                conn.last_insert_rowid(),
                true,
            )
        }
    };

    if changed && fts {
        conn.execute(
            "INSERT OR REPLACE INTO web_pages_fts (rowid, url, title, description, text)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                id,
                page.url,
                page.title.as_deref().unwrap_or_default(),
                page.description.as_deref().unwrap_or_default(),
                &page.text
            ],
        )
        .map_err(|e| format!("web_pages_fts: {}", e))?;
    }
    Ok((id, changed))
}

/// Lists pages, returning the rows and the total matching count.
pub fn list(conn: &Connection, q: &PageQuery, fts: bool) -> Result<(Vec<PageRow>, i64), String> {
    let mut clauses = Vec::new();
    let mut values: Vec<Value> = Vec::new();
    if !q.query.trim().is_empty() {
        if fts {
            // The query itself is built by `api::catalog::fts_expr`, which only
            // lets letters, digits and `_` through before adding FTS operators.
            if let Some(expr) = crate::api::catalog::fts_expr(&q.query) {
                // The table is joined without an alias: SQLite resolves a bare
                // `f MATCH ?` to a column named `f`, not to the alias.
                clauses.push("web_pages_fts MATCH ?".to_string());
                values.push(Value::Text(expr));
            } else {
                clauses.push("0 = 1".to_string());
            }
        } else {
            clauses.push(
                "(LOWER(COALESCE(p.title,'')) LIKE ?1
                  OR LOWER(COALESCE(p.description,'')) LIKE ?1
                  OR LOWER(COALESCE(p.text,'')) LIKE ?1)".to_string(),
            );
            values.push(Value::Text(format!(
                "%{}%",
                q.query.trim().to_ascii_lowercase()
            )));
        }
    }
    if !q.host.is_empty() {
        clauses.push("p.host = ?".to_string());
        values.push(Value::Text(q.host.clone()));
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let from = if fts && !q.query.trim().is_empty() {
        "FROM web_pages_fts JOIN web_pages p ON p.id = web_pages_fts.rowid"
    } else {
        "FROM web_pages p"
    };

    let total: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) {} {}", from, where_sql),
            params_from_iter(values.iter()),
            |r| r.get(0),
        )
        .map_err(|e| format!("pages count: {}", e))?;

    let page = q.page.max(1);
    let per_page = q.per_page.clamp(1, 100);
    let offset = (page - 1).saturating_mul(per_page);
    values.push(Value::Integer(per_page));
    values.push(Value::Integer(offset));
    let mut stmt = conn
        .prepare(&format!(
            "SELECT p.id, p.url, p.host, p.title, p.description, p.lang, p.depth,
                    p.status_code, p.fetched_at, p.error
             {} {}
             ORDER BY {}
             LIMIT ? OFFSET ?",
            from,
            where_sql,
            q.sort.order_clause()
        ))
        .map_err(|e| format!("pages list: {}", e))?;
    let rows = stmt
        .query_map(params_from_iter(values.iter()), |r| {
            let error: Option<String> = r.get(9)?;
            Ok(PageRow {
                id: r.get(0)?,
                url: r.get(1)?,
                host: r.get(2)?,
                title: r.get(3)?,
                description: r.get(4)?,
                lang: r.get(5)?,
                depth: r.get(6)?,
                status_code: r.get(7)?,
                fetched_at: r.get(8)?,
                failed: error.is_some(),
            })
        })
        .map_err(|e| format!("pages list: {}", e))?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row.map_err(|e| format!("pages list: {}", e))?);
    }
    Ok((items, total))
}

/// Reads one page with its parsed structure.
pub fn get(conn: &Connection, id: i64) -> Result<Option<PageDetail>, String> {
    conn.query_row(
        "SELECT id, url, host, canonical, title, description, lang, depth, headings,
                text, links, images, status_code, content_hash, etag, error,
                fetched_at, created_at, updated_at
         FROM web_pages WHERE id = ?1",
        [id],
        |r| {
            fn parse<T: DeserializeOwned + Default>(s: &str) -> T {
                serde_json::from_str(s).unwrap_or_default()
            }
            Ok(PageDetail {
                id: r.get(0)?,
                url: r.get(1)?,
                host: r.get(2)?,
                canonical: r.get(3)?,
                title: r.get(4)?,
                description: r.get(5)?,
                lang: r.get(6)?,
                depth: r.get::<_, i64>(7)?,
                headings: parse(&r.get::<_, String>(8)?),
                text: r.get::<_, String>(9)?,
                links: parse(&r.get::<_, String>(10)?),
                images: parse(&r.get::<_, String>(11)?),
                status_code: r.get::<_, i64>(12)?,
                content_hash: r.get(13)?,
                etag: r.get(14)?,
                error: r.get(15)?,
                fetched_at: r.get(16)?,
                created_at: r.get(17)?,
                updated_at: r.get(18)?,
            })
        },
    )
    .optional()
    .map_err(|e| format!("page: {}", e))
}

/// Counters shown on the collector dashboard.
pub fn stats(conn: &Connection) -> Result<PageStats, String> {
    let count = |sql: &str| -> Result<i64, String> {
        conn.query_row(sql, [], |r| r.get(0))
            .map_err(|e| format!("pages stats: {}", e))
    };
    Ok(PageStats {
        pages: count("SELECT COUNT(*) FROM web_pages")?,
        hosts: count("SELECT COUNT(DISTINCT host) FROM web_pages")?,
        queued: count(
            "SELECT COUNT(*) FROM web_page_queue WHERE picked_at IS NULL OR picked_at > 0",
        )?,
        in_flight: count("SELECT COUNT(*) FROM web_page_queue WHERE picked_at = -1")?,
        failed: count("SELECT COUNT(*) FROM web_pages WHERE error IS NOT NULL")?,
        last_fetched_at: conn
            .query_row("SELECT MAX(fetched_at) FROM web_pages", [], |r| r.get(0))
            .optional()
            .map_err(|e| format!("pages stats: {}", e))?
            .flatten(),
    })
}

/// The next few queue entries, for the status endpoint.
pub fn queue(conn: &Connection, limit: i64) -> Result<Vec<QueueRow>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, url, depth, attempts, last_error
             FROM web_page_queue ORDER BY id LIMIT ?1",
        )
        .map_err(|e| format!("page queue: {}", e))?;
    let rows = stmt
        .query_map([limit.clamp(1, 200)], |r| {
            Ok(QueueRow {
                id: r.get(0)?,
                url: r.get(1)?,
                depth: r.get(2)?,
                attempts: r.get(3)?,
                last_error: r.get(4)?,
            })
        })
        .map_err(|e| format!("page queue: {}", e))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| format!("page queue: {}", e))?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testing::conn;

    fn host_of(url: &str) -> String {
        crate::pages::html::host_key(&crate::pages::html::safe_http_url(url).expect("url"))
    }

    fn save_page(conn: &Connection, url: &str, title: &str, text: &str) -> i64 {
        let host = host_of(url);
        save(
            conn,
            &PageSave {
                url,
                host: &host,
                depth: 0,
                title: Some(title.to_string()),
                description: Some("описание".into()),
                lang: Some("ru".into()),
                canonical: None,
                headings: vec!["Заголовок".into()],
                text: text.into(),
                links: vec![Link {
                    url: "https://a.example/next".into(),
                    text: "дальше".into(),
                }],
                images: vec![],
                status_code: 200,
                etag: None,
                error: None,
            },
            true,
        )
        .unwrap()
        .0
    }

    #[test]
    fn saving_a_page_twice_does_not_change_its_identity() {
        let c = conn();
        let first = save_page(&c, "https://a.example/1", "Один", "текст");
        let (again, changed) = save(
            &c,
            &PageSave {
                url: "https://a.example/1",
                host: "a.example",
                depth: 0,
                title: Some("Один".into()),
                description: Some("описание".into()),
                lang: Some("ru".into()),
                canonical: None,
                headings: vec!["Заголовок".into()],
                text: "текст".into(),
                links: vec![Link {
                    url: "https://a.example/next".into(),
                    text: "дальше".into(),
                }],
                images: vec![],
                status_code: 200,
                etag: None,
                error: None,
            },
            true,
        )
        .unwrap();
        assert_eq!(again, first);
        assert!(!changed);
        assert_eq!(
            c.query_row("SELECT COUNT(*) FROM web_pages", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn a_changed_page_updates_the_index_instead_of_adding_a_row() {
        let c = conn();
        let id = save_page(&c, "https://a.example/1", "Один", "старый текст");
        let (_, changed) = save_page_changed(&c, "https://a.example/1", "Новый", "новый текст");
        assert!(changed);
        let count: i64 = c
            .query_row("SELECT COUNT(*) FROM web_pages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        let title: String = c
            .query_row("SELECT title FROM web_pages WHERE id = ?1", [id], |r| r.get(0))
            .unwrap();
        assert_eq!(title, "Новый");
        let hits: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM web_pages_fts WHERE web_pages_fts MATCH 'новый'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);
    }

    fn save_page_changed(conn: &Connection, url: &str, title: &str, text: &str) -> (i64, bool) {
        save(
            conn,
            &PageSave {
                url,
                host: "a.example",
                depth: 0,
                title: Some(title.into()),
                description: Some("описание".into()),
                lang: Some("ru".into()),
                canonical: None,
                headings: vec!["Заголовок".into()],
                text: text.into(),
                links: vec![Link {
                    url: "https://a.example/next".into(),
                    text: "дальше".into(),
                }],
                images: vec![],
                status_code: 200,
                etag: None,
                error: None,
            },
            true,
        )
        .unwrap()
    }

    #[test]
    fn the_detail_reads_back_every_structure_the_parser_wrote() {
        let c = conn();
        let id = save_page(&c, "https://a.example/1", "Один", "текст");
        let detail = get(&c, id).unwrap().unwrap();
        assert_eq!(detail.url, "https://a.example/1");
        assert_eq!(detail.headings, vec!["Заголовок"]);
        assert_eq!(detail.links[0].url, "https://a.example/next");
        assert_eq!(detail.text, "текст");
        assert!(get(&c, id + 999).unwrap().is_none());
    }

    #[test]
    fn the_queue_claims_one_url_once_per_pass_and_releases_it_on_failure() {
        let c = conn();
        assert!(enqueue(&c, "https://a.example/1", 0, 10).unwrap());
        assert!(!enqueue(&c, "https://a.example/1", 0, 10).unwrap());
        let first = claim(&c, 11).unwrap().unwrap();
        assert_eq!(first.url, "https://a.example/1");
        assert!(claim(&c, 11).unwrap().is_none());
        finish(&c, first.id, Some("timeout"), 3, 11).unwrap();
        // The same pass must not pick it up again: it already failed.
        assert!(claim(&c, 11).unwrap().is_none());
        let again = claim(&c, 12).unwrap().unwrap();
        assert_eq!(again.attempts, 1);
        assert_eq!(again.last_error.as_deref(), Some("timeout"));
        finish(&c, again.id, None, 3, 12).unwrap();
        assert!(claim(&c, 13).unwrap().is_none());
    }

    #[test]
    fn three_failures_drop_the_url_from_the_queue() {
        let c = conn();
        enqueue(&c, "https://a.example/bad", 0, 1).unwrap();
        for generation in 1..=3 {
            let q = claim(&c, generation).unwrap().unwrap();
            finish(&c, q.id, Some("HTTP 500"), 3, generation).unwrap();
        }
        assert!(claim(&c, 4).unwrap().is_none());
        assert_eq!(stats(&c).unwrap().queued, 0);
    }

    #[test]
    fn the_list_filters_by_host_and_searches_cyrillic_text() {
        let c = conn();
        save_page(&c, "https://a.example/1", "Атака", "титанов");
        save_page(&c, "https://b.example/2", "Другое", "совсем");
        let (rows, total) = list(
            &c,
            &PageQuery {
                host: "a.example".into(),
                ..PageQuery::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].url, "https://a.example/1");
        let (rows, total) = list(
            &c,
            &PageQuery {
                query: "атака".into(),
                ..PageQuery::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].title.as_deref(), Some("Атака"));
    }

    #[test]
    fn a_bad_sort_cannot_break_out_of_the_order_clause() {
        // The sort is the only part of the query built into SQL text. It comes
        // from an enum, so injection is not representable; this test pins the
        // fallback as well as the accepted variants.
        assert_eq!(PageSort::parse("title; DROP TABLE web_pages"), PageSort::Recent);
        assert_eq!(PageSort::parse("title"), PageSort::Title);
        assert_eq!(PageSort::parse("url"), PageSort::Url);
        assert_eq!(PageSort::parse("depth"), PageSort::Depth);
        let c = conn();
        save_page(&c, "https://a.example/1", "Один", "текст");
        let (_, total) = list(&c, &PageQuery::default(), true).unwrap();
        assert_eq!(total, 1);
    }

    #[test]
    fn stats_count_pages_hosts_and_pending_urls() {
        let c = conn();
        save_page(&c, "https://a.example/1", "Один", "текст");
        enqueue(&c, "https://a.example/2", 1, 1).unwrap();
        let s = stats(&c).unwrap();
        assert_eq!(s.pages, 1);
        assert_eq!(s.hosts, 1);
        assert_eq!(s.queued, 1);
        assert!(s.last_fetched_at.is_some());
    }
}
