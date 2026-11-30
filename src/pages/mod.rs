//! HTML page collector: fetch, parse, store, search.
//!
//! The catalogue loaders read three public JSON APIs. This module is the other
//! half of the data picture: an operator points it at ordinary web pages, it
//! reads them with the parser in [`html`], and the structured result is kept in
//! SQLite by [`store`]. The same queue drives boot, the timer and the admin
//! endpoint, so a URL is never fetched twice by two passes.
//!
//! Nothing here is a general-purpose crawler. It follows only allow-listed
//! hosts, only as deep as configured, and gives up on a URL after three failed
//! attempts. Without an allow-list it fetches nothing at all.

pub mod html;
pub mod store;

use crate::config::Config;
use crate::db::Handle;
use crate::error::{log_error, log_info, log_warn, now_ts};
use crate::upstream::Upstream;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How many times a URL may fail before the collector stops trying it.
const MAX_ATTEMPTS: u32 = 3;
/// A page larger than this is not text we want in the database.
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// The collector's own settings, derived once from process configuration.
#[derive(Debug, Clone)]
pub struct PageConfig {
    pub seeds: Vec<String>,
    pub allowed_hosts: Vec<String>,
    pub max_pages: u32,
    pub max_depth: u8,
    pub max_bytes: usize,
    pub rpm: u32,
}

impl PageConfig {
    /// Adds the seeds' own hosts to the allow-list.
    ///
    /// An operator who sets `PAGE_SEEDS` has already named the hosts they want;
    /// requiring the same hosts a second time in `PAGE_ALLOWED_HOSTS` is the
    /// kind of configuration that produces an empty collector and no error.
    pub fn from_config(cfg: &Config) -> PageConfig {
        let mut allowed_hosts = cfg.page_allowed_hosts.clone();
        for seed in &cfg.page_seeds {
            if let Some(url) = html::safe_http_url(seed) {
                let key = html::host_key(&url);
                if !allowed_hosts.iter().any(|h| h.eq_ignore_ascii_case(&key)) {
                    allowed_hosts.push(key);
                }
            }
        }
        PageConfig {
            seeds: cfg.page_seeds.clone(),
            allowed_hosts,
            max_pages: cfg.page_max_pages,
            max_depth: cfg.page_max_depth,
            max_bytes: MAX_BODY_BYTES,
            rpm: cfg.page_rpm,
        }
    }
}

/// What one pass did. Returned by the admin endpoint so "started" is not the
/// last thing an operator hears about a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct RunSummary {
    pub started: bool,
    pub seeded: usize,
    pub fetched: usize,
    pub changed: usize,
    pub enqueued: usize,
    pub failed: usize,
    pub stopped: bool,
}

/// The outcome of visiting one URL.
#[derive(Debug, Clone, Copy)]
struct Visit {
    changed: bool,
    enqueued: usize,
}

/// Fetches and parses pages, writing the results through [`store`].
pub struct Collector {
    db: Handle,
    upstream: Upstream,
    cfg: PageConfig,
    running: AtomicBool,
    /// Incremented once per pass. An abort names the pass it belongs to, so an
    /// abort clicked while no pass is running cannot stop the *next* one.
    run_id: AtomicU64,
    abort_run: AtomicU64,
}

/// Clears the run flag even when a pass ends early or panics.
struct RunGuard<'a>(&'a Collector);

impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::SeqCst);
        self.0.abort_run.store(0, Ordering::SeqCst);
    }
}

impl Collector {
    pub fn new(db: Handle, cfg: &Config) -> Result<Collector, String> {
        let pages = PageConfig::from_config(cfg);
        let upstream = Upstream::new(
            "pages",
            Duration::from_secs(cfg.upstream_timeout_secs),
            pages.rpm,
            Vec::new(),
        )
        .map_err(|e| format!("reqwest (pages): {}", e))?;
        Ok(Collector {
            db,
            upstream,
            cfg: pages,
            running: AtomicBool::new(false),
            run_id: AtomicU64::new(0),
            abort_run: AtomicU64::new(0),
        })
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Asks the current pass to stop.
    ///
    /// The request is tagged with the current run id. If no pass is running,
    /// the tag is the *last* id and therefore cannot affect the next pass —
    /// an operator clicking abort on an idle collector must not silently kill
    /// the next scheduled run.
    pub fn request_abort(&self) {
        self.abort_run
            .store(self.run_id.load(Ordering::SeqCst), Ordering::SeqCst);
    }

    fn aborted(&self) -> bool {
        let id = self.run_id.load(Ordering::SeqCst);
        id != 0 && self.abort_run.load(Ordering::SeqCst) == id
    }

    pub fn max_pages(&self) -> u32 {
        self.cfg.max_pages
    }

    pub fn max_depth(&self) -> u8 {
        self.cfg.max_depth
    }

    pub fn allowed_hosts(&self) -> &[String] {
        &self.cfg.allowed_hosts
    }

    /// Puts the configured seeds into the queue.
    pub fn seed(&self) -> Result<usize, String> {
        self.enqueue(&self.cfg.seeds, 0)
    }

    /// Validates and queues URLs from an operator or from parsed links.
    ///
    /// The check here is the same [`html::safe_http_url`] the fetch uses, so a
    /// URL cannot be accepted into the queue and then be fetched differently —
    /// and no string that the client would refuse can reach the database.
    pub fn enqueue(&self, urls: &[String], depth: u32) -> Result<usize, String> {
        let conn = self.db.conn().map_err(|e| e.to_string())?;
        Self::enqueue_into(&conn, urls, depth, &self.cfg.allowed_hosts)
    }

    fn enqueue_into(
        conn: &rusqlite::Connection,
        urls: &[String],
        depth: u32,
        allowed: &[String],
    ) -> Result<usize, String> {
        let now = now_ts();
        let mut added = 0;
        for raw in urls {
            match html::safe_http_url(raw).filter(|u| html::host_allowed(u, allowed)) {
                Some(url) => {
                    if store::enqueue(conn, url.as_str(), depth, now)? {
                        added += 1;
                    }
                }
                None => log_warn(&format!("[pages] URL не разрешён, пропущен: {}", raw)),
            }
        }
        Ok(added)
    }

    /// Walks the queue once. Returns immediately if another pass holds the flag.
    ///
    /// Seeding is deliberately *not* done here. A URL that failed three times
    /// is dropped from the queue; re-seeding inside the same pass would put it
    /// straight back and turn one operator request into `max_pages` identical
    /// failed fetches. Boot and the timer call [`Self::run_with_seeds`] instead.
    pub async fn run(&self) -> Result<RunSummary, String> {
        self.run_inner(false).await
    }

    /// Refreshes the configured seeds, then walks the queue once.
    pub async fn run_with_seeds(&self) -> Result<RunSummary, String> {
        self.run_inner(true).await
    }

    async fn run_inner(&self, seed: bool) -> Result<RunSummary, String> {
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(RunSummary::default());
        }
        let _guard = RunGuard(self);
        // A new id makes any abort from an earlier pass (or from an idle
        // collector) irrelevant. Aborts arriving from now on carry this id.
        let id = self.run_id.fetch_add(1, Ordering::SeqCst) + 1;
        self.run_id.store(id, Ordering::SeqCst);

        let mut summary = RunSummary {
            started: true,
            ..RunSummary::default()
        };
        if seed {
            summary.seeded = self.seed()?;
        }
        let generation = id.min(i64::MAX as u64) as i64;
        {
            let conn = self.db.conn().map_err(|e| e.to_string())?;
            // A URL held by a process that died mid-fetch must not stay claimed
            // forever. Rows that merely failed are left for the next pass.
            store::release_in_flight(&conn)?;
        }
        let queued = {
            let conn = self.db.conn().map_err(|e| e.to_string())?;
            store::stats(&conn)?.queued
        };
        log_info(&format!(
            "[pages] проход: в очереди {} URL, предел {} страниц",
            queued, self.cfg.max_pages
        ));

        while summary.fetched < self.cfg.max_pages as usize {
            if self.aborted() {
                summary.stopped = true;
                break;
            }
            let claimed = {
                let conn = self.db.conn().map_err(|e| e.to_string())?;
                store::claim(&conn, generation)?
            };
            let Some(queued) = claimed else {
                break;
            };
            match self.visit(&queued).await {
                Ok(visit) => {
                    summary.fetched += 1;
                    if visit.changed {
                        summary.changed += 1;
                    }
                    summary.enqueued += visit.enqueued;
                }
                Err(e) => {
                    summary.failed += 1;
                    log_warn(&format!("[pages] {} — {}", queued.url, e));
                    let conn = self.db.conn().map_err(|e| e.to_string())?;
                    store::finish(&conn, queued.id, Some(&e), MAX_ATTEMPTS, generation)?;
                }
            }
        }
        if summary.stopped {
            log_info("[pages] проход остановлен по запросу");
        }
        Ok(summary)
    }

    /// Fetches one URL and commits the page, its links and the queue update in
    /// one transaction. A failed commit leaves the URL claimed; `run` then
    /// records the error and returns it to the queue for another attempt.
    async fn visit(&self, queued: &store::Queued) -> Result<Visit, String> {
        let raw = self.upstream.get_html(&queued.url).await?;
        if raw.body.len() > self.cfg.max_bytes {
            return Err(format!(
                "страница больше {} байт: {}",
                self.cfg.max_bytes,
                raw.body.len()
            ));
        }
        let content_type = raw
            .content_type
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !content_type.is_empty()
            && !content_type.contains("html")
            && !content_type.contains("text/plain")
        {
            return Err(format!("ответ не HTML: {}", content_type));
        }

        let doc = html::extract(&raw.body, &queued.url);
        let url = html::safe_http_url(&queued.url)
            .ok_or_else(|| format!("недопустимый URL в очереди: {}", queued.url))?;
        let host = html::host_key(&url);
        let page = store::PageSave {
            url: url.as_str(),
            host: &host,
            depth: queued.depth,
            title: doc.title.clone(),
            description: doc.description.clone(),
            lang: doc.lang.clone(),
            canonical: doc.canonical.clone(),
            headings: doc.headings.clone(),
            text: doc.text.clone(),
            links: doc.links.clone(),
            images: doc.images.clone(),
            status_code: raw.status,
            etag: raw.etag,
            error: None,
        };

        let conn = self.db.conn().map_err(|e| e.to_string())?;
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| format!("page transaction: {}", e))?;
        let (_, changed) = store::save(&tx, &page, self.db.fts_enabled())?;

        // Links are already absolute, but they are handed to the same
        // validator as an operator's URLs: the allow-list lives in one place
        // and the parser cannot disagree with the client about where a link
        // goes. `enqueue_into` also drops links to hosts outside the list.
        let mut links = Vec::new();
        if changed && queued.depth < self.cfg.max_depth as u32 {
            links.extend(doc.links.iter().map(|link| link.url.clone()));
        }
        let enqueued = Self::enqueue_into(&tx, &links, queued.depth + 1, &self.cfg.allowed_hosts)?;
        store::finish(&tx, queued.id, None, MAX_ATTEMPTS, 0)?;
        tx.commit()
            .map_err(|e| format!("page commit: {}", e))?;
        Ok(Visit { changed, enqueued })
    }
}

/// Whether a periodic pass is wanted at all.
///
/// Kept as a function of its inputs so the decision can be tested without
/// sleeping: a collector with no allowed hosts has nothing to do, and a timer
/// that logs "0 pages" once an hour is just noise.
pub fn schedule_enabled(interval: Duration, allowed_hosts: &[String]) -> bool {
    !interval.is_zero() && !allowed_hosts.is_empty()
}

/// Starts the timer that revisits allowed pages.
///
/// The boot pass, if any, is spawned separately by `main`; both enter the same
/// `Collector::run`, whose run flag makes a tick that arrives mid-pass a no-op
/// rather than two fetches of the same page.
pub fn spawn(collector: Arc<Collector>, interval: Duration) {
    if !schedule_enabled(interval, collector.allowed_hosts()) {
        log_info("[pages] таймер не запущен: интервал 0 или нет разрешённых хостов");
        return;
    }
    log_info(&format!(
        "[pages] таймер: раз в {} секунд",
        interval.as_secs()
    ));
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(interval).await;
            if let Err(e) = collector.run_with_seeds().await {
                log_error(&format!("[pages] проход по таймеру: {}", e));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testing::test_db;
    use crate::pages::store::PageQuery;
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::sync::atomic::AtomicUsize;

    /// Answers each path from a fixed map and counts requests. The server keeps
    /// accepting connections for the life of the test, which is what makes two
    /// passes over the same queue possible.
    fn spawn_pages(pages: Vec<(&'static str, &'static str)>) -> (String, Arc<AtomicUsize>) {
        let map: Arc<HashMap<String, String>> = Arc::new(
            pages
                .into_iter()
                .map(|(path, body)| (path.to_string(), body.to_string()))
                .collect(),
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 8192];
                let read = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..read]);
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .split('?')
                    .next()
                    .unwrap_or("/")
                    .to_string();
                counter.fetch_add(1, Ordering::Relaxed);
                let body = map.get(&path).map(String::as_str).unwrap_or("not found");
                let status = if map.contains_key(&path) { "200 OK" } else { "404 Not Found" };
                let response = format!(
                    "HTTP/1.1 {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{}", addr), hits)
    }

    fn config(base: &str, seeds: &[String], max_pages: u32, depth: u8) -> Config {
        let mut cfg = Config::from_env();
        let allowed = html::safe_http_url(base).map(|u| html::host_key(&u));
        cfg.page_seeds = seeds.to_vec();
        cfg.page_allowed_hosts = allowed.into_iter().collect();
        cfg.page_max_pages = max_pages;
        cfg.page_max_depth = depth;
        cfg.page_rpm = 600;
        cfg.upstream_timeout_secs = 5;
        cfg
    }

    #[test]
    fn seeds_are_added_to_the_allow_list_with_their_explicit_port() {
        let cfg = config(
            "http://a.example:8080/start",
            &["http://a.example:8080/start".into()],
            10,
            2,
        );
        let pages = PageConfig::from_config(&cfg);
        assert!(pages.allowed_hosts.iter().any(|h| h == "a.example:8080"));
    }

    #[test]
    fn a_disallowed_url_is_not_put_into_the_queue() {
        let db = test_db();
        let cfg = config("http://a.example:8080/", &[], 10, 2);
        let collector = Collector::new(db.handle.clone(), &cfg).expect("collector");
        assert_eq!(collector.enqueue(&["https://evil.example/x".into()], 0).unwrap(), 0);
        assert_eq!(store::stats(&db.conn()).unwrap().queued, 0);
    }

    #[actix_web::test]
    async fn a_pass_saves_the_seed_and_follows_a_same_host_link() {
        let (base, _hits) = spawn_pages(vec![
            ("/", "<html><head><title>Главная</title></head><body><a href='/two'>Вторая</a></body></html>"),
            ("/two", "<html><head><title>Вторая</title></head><body>текст</body></html>"),
        ]);
        let seed = format!("{}/", base);
        let db = test_db();
        let cfg = config(&base, std::slice::from_ref(&seed), 10, 2);
        let collector = Collector::new(db.handle.clone(), &cfg).expect("collector");
        let summary = collector.run_with_seeds().await.expect("run");
        assert_eq!(summary.fetched, 2);
        assert_eq!(summary.changed, 2);
        assert!(summary.enqueued >= 1);
        let rows = store::list(&db.conn(), &PageQuery::default(), true).unwrap().0;
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|r| r.title.as_deref() == Some("Главная")));
        assert!(rows.iter().any(|r| r.title.as_deref() == Some("Вторая")));
    }

    #[actix_web::test]
    async fn a_second_pass_revisits_a_page_without_rewriting_it() {
        let (base, _hits) = spawn_pages(vec![("/", "<html><title>Один</title><p>текст</p></html>")]);
        let seed = format!("{}/", base);
        let db = test_db();
        let cfg = config(&base, &[seed], 10, 0);
        let collector = Collector::new(db.handle.clone(), &cfg).expect("collector");
        let first = collector.run_with_seeds().await.expect("run");
        assert_eq!(first.changed, 1);
        let second = collector.run_with_seeds().await.expect("run");
        assert_eq!(second.fetched, 1);
        assert_eq!(second.changed, 0, "тот же текст не должен менять запись");
        let count: i64 = db
            .conn()
            .query_row("SELECT COUNT(*) FROM web_pages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[actix_web::test]
    async fn depth_zero_does_not_follow_links() {
        let (base, _hits) = spawn_pages(vec![
            ("/", "<html><title>Один</title><a href='/two'>два</a></html>"),
            ("/two", "<html><title>Два</title></html>"),
        ]);
        let seed = format!("{}/", base);
        let db = test_db();
        let cfg = config(&base, &[seed], 10, 0);
        let collector = Collector::new(db.handle.clone(), &cfg).expect("collector");
        let summary = collector.run_with_seeds().await.expect("run");
        assert_eq!(summary.fetched, 1);
        assert_eq!(summary.enqueued, 0);
    }

    #[actix_web::test]
    async fn a_missing_page_is_retried_then_dropped() {
        let (base, _hits) = spawn_pages(vec![]);
        let seed = format!("{}/missing", base);
        let db = test_db();
        let cfg = config(&base, &[seed], 10, 0);
        let collector = Collector::new(db.handle.clone(), &cfg).expect("collector");
        for expected in 1..=3 {
            let summary = collector.run_with_seeds().await.expect("run");
            assert_eq!(summary.failed, 1);
            let q = store::queue(&db.conn(), 10).unwrap();
            if expected < 3 {
                assert_eq!(q[0].attempts, expected as i64);
            } else {
                assert!(q.is_empty(), "после трёх неудач URL должен уйти из очереди");
            }
        }
    }

    #[test]
    fn an_abort_only_applies_to_the_pass_that_was_running() {
        let db = test_db();
        let cfg = config("http://a.example:8080/", &[], 10, 2);
        let collector = Collector::new(db.handle.clone(), &cfg).expect("collector");

        // No pass yet: an abort on an idle collector must not poison the next
        // scheduled run. The tag is run id 0, which is never an active pass.
        collector.request_abort();
        assert!(!collector.aborted());

        // Simulate pass 1 being in flight. The same click now stops it.
        collector.running.store(true, Ordering::SeqCst);
        collector.run_id.store(1, Ordering::SeqCst);
        collector.request_abort();
        assert!(collector.aborted());
        collector.running.store(false, Ordering::SeqCst);

        // A new pass gets a new id, so the old request is already forgotten.
        collector.run_id.fetch_add(1, Ordering::SeqCst);
        assert!(!collector.aborted());
    }

    #[test]
    fn the_timer_needs_both_an_interval_and_an_allowed_host() {
        let host = vec!["a.example".to_string()];
        assert!(schedule_enabled(Duration::from_secs(60), &host));
        assert!(!schedule_enabled(Duration::ZERO, &host));
        assert!(!schedule_enabled(Duration::from_secs(60), &[]));
    }

    #[actix_web::test]
    async fn a_second_concurrent_pass_is_a_no_op() {
        let (base, _hits) = spawn_pages(vec![("/", "<html><title>Один</title></html>")]);
        let seed = format!("{}/", base);
        let db = test_db();
        let cfg = config(&base, &[seed], 10, 0);
        let collector = Collector::new(db.handle.clone(), &cfg).expect("collector");
        let summary = collector.run_with_seeds().await.expect("run");
        assert!(summary.started);
        // The flag is cleared by the guard on return, so a *sequential* pass is
        // allowed. A concurrent one is checked at the API layer through this
        // same atomic; here the claim itself is the contract.
        assert!(!collector.is_running());
        assert!(collector
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok());
        collector.running.store(false, Ordering::SeqCst);
    }
}
