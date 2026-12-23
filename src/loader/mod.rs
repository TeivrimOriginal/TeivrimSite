//! Catalogue sync.
//!
//! The three sources are walked in a fixed order because they join into each
//! other: AniList defines the row set, Kitsu attaches ratings and external ids
//! through `mappings`, and Shikimori attaches Russian titles by name. Genres
//! and the search index are rebuilt once, at the end.
//!
//! The previous version started Kitsu and the genre matcher on `sleep(30)` and
//! `sleep(120)` timers relative to process start, which is a race: on a slow
//! or already-warm run the genre matcher saw a half-populated table and the
//! sleeps were pure guesswork. Sequencing with `await` removes the guesswork.

pub mod anilist;
pub mod genres;
pub mod kitsu;
pub mod kitsu_cast;
pub mod schedule;
pub mod shikimori;

use crate::config::Config;
use crate::db::Handle;
use crate::error::{log_error, log_info};
use crate::sources::Sources;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// One import stage: a name for the log, and how to start it.
///
/// The future is boxed so every stage has the same type and the ordered run
/// below is a plain `for` loop instead of three hand-written awaits.
type Stage = (
    &'static str,
    fn(Ctx) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>,
);

/// Set to true to ask a running sync to stop after the current page.
pub static ABORT: AtomicBool = AtomicBool::new(false);

/// Whether a pass over the sources is in flight.
///
/// There are three ways to start one — boot, the refresh timer and the admin
/// endpoint — and none of them used to know about the others. Two passes at
/// once do not fail loudly: they walk the same `(source, task)` checkpoints, so
/// each overwrites the other's page counter, and they double the request rate
/// against APIs that answer 429 when you ask twice as often. One flag, claimed
/// before the run and released after, is enough.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Serialises the tests that read or write [`RUNNING`].
///
/// The flag is process-wide and the test harness runs tests in parallel, so
/// without this a test that claims a pass makes an unrelated assertion about
/// `running == false` fail at random. Every test that touches the flag takes
/// this, including the endpoint tests that read it.
///
/// An async mutex rather than `std::sync::Mutex` because the tests that use it
/// hold it across an `await` — a request that goes out and comes back.
#[cfg(test)]
pub(crate) static RUN_FLAG_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

pub fn is_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// Releases the run flag when dropped.
///
/// Dropping rather than an explicit call at the end of the run is what keeps a
/// panic inside a loader from leaving the process permanently unable to sync.
#[must_use = "the run flag is released when the guard goes out of scope"]
pub struct RunGuard;

impl Drop for RunGuard {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// Claims the right to run. `None` means a pass is already in flight.
pub fn try_begin_run() -> Option<RunGuard> {
    RUNNING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .ok()
        .map(|_| RunGuard)
}

pub fn request_abort() {
    ABORT.store(true, Ordering::Relaxed);
}

pub fn clear_abort() {
    ABORT.store(false, Ordering::Relaxed);
}

fn aborted() -> bool {
    ABORT.load(Ordering::Relaxed)
}

/// How many pages may fail in a row before the loader gives up on this sort.
const MAX_CONSECUTIVE_FAILURES: u32 = 3;

/// What to do after a page failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnError {
    /// Ask for the next page.
    NextPage,
    /// Stop this sort and move on: the source is unavailable.
    NextSort,
}

/// Counter of consecutive failures.
///
/// Three in a row ends the sort. Without it a source that answers HTTP 500 to
/// everything turns one sort into `MAX_PAGES` identical retries and a log of
/// thousands of the same line; with it the loader moves to the next sort while
/// the catalogue is still half-built.
///
/// It is a type of its own rather than a bare `u32` in three loaders: the
/// decision is identical in all of them, so it is written and tested once.
pub struct Failures {
    streak: u32,
}

impl Failures {
    pub fn new() -> Failures {
        Failures { streak: 0 }
    }

    /// A page came back: the run is healthy again.
    pub fn reset(&mut self) {
        self.streak = 0;
    }

    pub fn streak(&self) -> u32 {
        self.streak
    }

    /// A page failed. Returns what the loop should do next.
    pub fn record(&mut self) -> OnError {
        self.streak += 1;
        if self.streak >= MAX_CONSECUTIVE_FAILURES {
            OnError::NextSort
        } else {
            OnError::NextPage
        }
    }
}

#[derive(Clone)]
pub struct Ctx {
    pub db: Handle,
    pub sources: Arc<Sources>,
    pub cfg: Arc<Config>,
}

impl Ctx {
    pub fn abort_requested(&self) -> bool {
        aborted()
    }
}

/// Runs every enabled source to completion, then rebuilds derived data.
/// Safe to call again at any time: each stage resumes from its checkpoint.
///
/// Skips the run if one is already in flight, and says so. This is the entry
/// point for the callers that do not care whether they won the race; the admin
/// endpoint, which has to answer the question, claims the run itself and calls
/// [`run_claimed`].
pub async fn run_all(ctx: Ctx) -> bool {
    let Some(_guard) = try_begin_run() else {
        log_info("=== синхронизация уже выполняется, запуск пропущен ===");
        return false;
    };
    run_claimed(ctx).await;
    true
}

/// The body of a pass, for a caller that already holds the [`RunGuard`].
pub async fn run_claimed(ctx: Ctx) {
    // Before anything can fail. A pass that ends with tasks still open was
    // either interrupted or gave up, and the flag alone cannot say which — it is
    // released by `Drop` either way, so the progress page went from "running"
    // straight back to "idle" with nothing in between. A panic inside a loader
    // was the worst case: `mark_error` is never reached on the way out, so the
    // record of the crash existed only in the log of a process that had already
    // died.
    let _pass = PassGuard { ctx: ctx.clone() };
    clear_abort();

    let started = std::time::Instant::now();
    log_info("=== синхронизация каталога ===");

    // A full import takes hours at the public rate limits, and the search index
    // was only rebuilt once at the very end, so anyone visiting during the
    // import got an empty result set for `q`. Rebuilding periodically makes
    // search usable while the catalogue is still filling up.
    let indexer = ctx.clone();
    let index_handle = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(120)).await;
            if indexer.abort_requested() {
                return;
            }
            if let Err(e) = rebuild_index(&indexer).await {
                log_error(&format!("[index] промежуточная пересборка: {}", e));
            }
        }
    });

    // The order is a dependency chain, not a preference: AniList defines the
    // row set, Kitsu attaches ratings and external ids through `mappings`, and
    // Shikimori attaches Russian titles by name.
    //
    // The boxed future is what lets the three sit in one array: each stage is an
    // `async fn`, and awaiting them through a uniform type is what turns "run
    // these in order" into a loop.
    let stages: [Stage; 3] = [
        ("anilist", |c| Box::pin(anilist::run(c))),
        ("kitsu", |c| Box::pin(kitsu::run(c))),
        ("shikimori", |c| Box::pin(shikimori::run(c))),
    ];

    for (name, stage) in stages {
        if let Err(e) = db_mark(&ctx, name).await {
            log_error(&format!("[{}] {}", name, e));
            continue;
        }
        if let Err(e) = stage(ctx.clone()).await {
            log_error(&format!("[{}] {}", name, e));
        }
        if ctx.abort_requested() {
            log_info(&format!(
                "=== синхронизация прервана по запросу на этапе {} ({} с) ===",
                name,
                started.elapsed().as_secs()
            ));
            index_handle.abort();
            return;
        }
    }

    // Cast and staff, after the catalogue so there is something to walk.
    if let Err(e) = kitsu_cast::run(ctx.clone(), ctx.cfg.kitsu_enrich_limit).await {
        log_error(&format!("[kitsu/cast] {}", e));
    }
    index_handle.abort();
    if ctx.abort_requested() {
        log_info("=== синхронизация прервана по запросу (дополнительные данные) ===");
        return;
    }

    // Derived tables only make sense once every source has landed.
    if let Err(e) = genres::match_all(ctx.clone()).await {
        log_error(&format!("[genres] {}", e));
    }
    if let Err(e) = rebuild_index(&ctx).await {
        log_error(&format!("[index] {}", e));
    }

    summarize(&ctx).await;
    log_info(&format!(
        "=== синхронизация завершена за {} ===",
        human_secs(started.elapsed().as_secs())
    ));
}

/// Leaves a record of a pass that did not get to the end.
///
/// A guard rather than a call at the end, because the two ways a pass stops
/// early — a panic inside a loader and an operator pressing stop — both unwind
/// past the place a closing call would have to sit. `Drop` runs for both.
///
/// The message distinguishes them: a deliberate stop is not a failure, and an
/// operator who stopped a multi-hour import should not find a red row on the
/// progress page afterwards.
struct PassGuard {
    ctx: Ctx,
}

impl Drop for PassGuard {
    fn drop(&mut self) {
        let reason = if self.ctx.abort_requested() {
            "синхронизация остановлена по запросу"
        } else {
            "проход прерван, не все задачи завершены"
        };
        let result = self.ctx.db.with(|c| crate::db::mark_interrupted(c, reason));
        match result {
            Ok(0) => {}
            Ok(n) => crate::error::log_warn(&format!("[sync] {} ({} задач)", reason, n)),
            Err(e) => log_error(&format!("[sync] не удалось записать итог прохода: {}", e)),
        }
    }
}

async fn db_mark(ctx: &Ctx, source: &str) -> Result<(), String> {    let conn = ctx.db.conn().map_err(|e| e.to_string())?;
    crate::db::mark_started(&conn, source).map_err(|e| e.to_string())
}

async fn rebuild_index(ctx: &Ctx) -> Result<(), String> {
    if !ctx.db.fts_enabled() {
        return Ok(());
    }
    let db = ctx.db.clone();
    let n = tokio::task::spawn_blocking(move || {
        let conn = db.conn().map_err(|e| e.to_string())?;
        crate::db::rebuild_fts(&conn).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    log_info(&format!("[index] поисковый индекс: {} записей", n));
    Ok(())
}

async fn summarize(ctx: &Ctx) {
    let db = ctx.db.clone();
    let handle = tokio::task::spawn_blocking(move || {
        db.with(|c| -> Result<serde_json::Value, rusqlite::Error> {
            Ok(serde_json::json!({
                "anime": c.query_row("SELECT COUNT(*) FROM anime", [], |r| r.get::<_, i64>(0))?,
                "with_russian": c.query_row(
                    "SELECT COUNT(*) FROM anime WHERE title_russian IS NOT NULL AND title_russian <> ''",
                    [], |r| r.get::<_, i64>(0))?,
                "with_kitsu": c.query_row(
                    "SELECT COUNT(*) FROM anime WHERE kitsu_id IS NOT NULL", [], |r| r.get::<_, i64>(0))?,
                "with_anilist": c.query_row(
                    "SELECT COUNT(*) FROM anime WHERE anilist_id IS NOT NULL", [], |r| r.get::<_, i64>(0))?,
                "genres": c.query_row("SELECT COUNT(*) FROM genres", [], |r| r.get::<_, i64>(0))?,
            }))
        })
    });

    // `Handle::with` maps the rusqlite error into PoolError, so the awaited
    // join handle yields Result<Result<Value, PoolError>, JoinError>.
    let Ok(Ok(stats)) = handle.await else {
        return;
    };
    log_info(&format!(
        "[итог] всего {} | AniList {} | Kitsu {} | с русским названием {} | жанров {}",
        stats["anime"], stats["with_anilist"], stats["with_kitsu"], stats["with_russian"], stats["genres"]
    ));
}

pub fn human_secs(s: u64) -> String {
    if s < 60 {
        format!("{} с", s)
    } else if s < 3600 {
        format!("{} мин {} с", s / 60, s % 60)
    } else {
        format!("{} ч {} мин", s / 3600, (s % 3600) / 60)
    }
}

/// Lowercased, whitespace-collapsed key used for cross-source title matching.
pub fn title_key(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true; // also trims the front
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Turns the `<p>…</p><p>…</p>` fragments AniList and Kitsu use for
/// descriptions into plain text with paragraph breaks as newlines. The API
/// serves text, never HTML, so the markup must not reach a client.
pub fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    let mut tag = String::new();
    for ch in s.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag.clear();
            }
            '>' => {
                if in_tag {
                    in_tag = false;
                    let t = tag.trim().to_ascii_lowercase();
                    if matches!(t.as_str(), "br" | "br/" | "/p" | "p") {
                        out.push('\n');
                    }
                } else {
                    // A `>` that closes nothing is text. Descriptions contain
                    // comparisons ("серия 3 > серия 2"), and dropping the
                    // character silently rewrote the sentence.
                    out.push('>');
                }
            }
            _ if in_tag => tag.push(ch),
            _ => out.push(ch),
        }
    }
    // Unescape the handful of entities the sources actually emit.
    let mut text = String::with_capacity(out.len());
    for line in out.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(t);
    }
    decode_entities(&text).trim().to_string()
}

/// Decodes HTML entities in one left-to-right pass.
///
/// A chain of `str::replace` calls cannot do this: it rewrites its own output,
/// so `&amp;lt;` becomes `<` instead of the `&lt;` the source actually sent.
/// Inventing markup is exactly what this function exists to prevent.
fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }

    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        // A named entity is at most six characters and a numeric one about ten.
        // Anything longer before a ';' is a bare ampersand, not an entity.
        let window = &tail[..tail.len().min(12)];
        match window.find(';') {
            Some(end) => {
                let name = &window[1..end];
                match decode_entity(name) {
                    Some(decoded) => out.push_str(&decoded),
                    None => {
                        out.push('&');
                        out.push_str(name);
                        out.push(';');
                    }
                }
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// One entity body, without the `&` or the `;`. `None` means "not an entity we
/// know", and the caller leaves the text as it found it.
///
/// The set is what the three sources actually emit. Numeric references are
/// handled generically below, which covers the long tail of typographic codes
/// without a table entry each.
fn decode_entity(body: &str) -> Option<String> {
    let named = match body {
        "quot" => "\"",
        "amp" => "&",
        "apos" => "'",
        "lt" => "<",
        "gt" => ">",
        "nbsp" => " ",
        "hellip" => "…",
        "mdash" => "—",
        "ndash" => "–",
        "lsquo" => "\u{2018}",
        "rsquo" => "\u{2019}",
        "ldquo" => "\u{201C}",
        "rdquo" => "\u{201D}",
        "laquo" => "«",
        "raquo" => "»",
        "middot" => "·",
        "bull" => "•",
        _ => return decode_numeric(body),
    };
    Some(named.to_string())
}

fn decode_numeric(body: &str) -> Option<String> {
    // &#NN; and &#xNN;. `from_u32` rejects the surrogate range, so a crafted
    // `&#xD800;` cannot smuggle an invalid code point through.
    let digits = body.strip_prefix('#')?;
    let code = match digits.strip_prefix('x').or_else(|| digits.strip_prefix('X')) {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => digits.parse::<u32>().ok()?,
    };
    char::from_u32(code).map(|c| c.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // ------------------------------------------------------------ title_key

    #[test]
    fn title_key_lowercases_and_collapses_whitespace() {
        assert_eq!(title_key("Shingeki no Kyojin"), "shingeki no kyojin");
        assert_eq!(title_key("a   b"), "a b");
        assert_eq!(title_key("a\t\nb"), "a b");
    }

    #[test]
    fn title_key_trims_both_ends() {
        // `prev_space` starts as true, which is what trims the front; the loop
        // at the end handles the back.
        assert_eq!(title_key("   "), "");
        assert_eq!(title_key("\t\n Frieren \r\n"), "frieren");
    }

    #[test]
    fn title_key_is_idempotent() {
        // The key is compared against a stored key during the Shikimori join, so
        // key(key(x)) == key(x) is what makes repeated normalisation safe.
        for s in [
            "Shingeki no Kyojin",
            "Атака Титанов",
            "  spaced  out  ",
            "Re:Zero",
            "",
            "Straße",
            "İstanbul",
        ] {
            let once = title_key(s);
            assert_eq!(title_key(&once), once, "not idempotent for {:?}", s);
        }
    }

    #[test]
    fn title_key_folds_case_for_cyrillic() {
        // This is the whole reason the join uses a computed key rather than the
        // raw title: SQLite's LIKE folds ASCII only.
        assert_eq!(title_key("АТАКА ТИТАНОВ"), title_key("Атака Титанов"));
        assert_ne!(title_key("АТАКА"), "АТАКА");
    }

    #[test]
    fn title_key_keeps_punctuation() {
        // Documented limitation, not an oversight: `Re:Zero` and `Re Zero` do
        // not join. Punctuation is significant in too many titles that folding it
        // would collide on pairs like "Re:Zero" / "Re Zero" being *different*
        // shows.
        assert_eq!(title_key("Re:Zero"), "re:zero");
        assert_ne!(title_key("Re:Zero"), title_key("Re Zero"));
    }

    #[test]
    fn title_key_handles_german_sharp_s() {
        // 'ß'.to_lowercase() is 'ß', not 'ss' — a note so the behaviour is not
        // mistaken for a bug when a German title fails to join.
        assert_eq!(title_key("STRAßE"), "straße");
    }

    // ------------------------------------------------------------ strip_html

    #[test]
    fn strip_html_turns_paragraphs_into_lines() {
        assert_eq!(strip_html("<p>One</p><p>Two</p>"), "One\nTwo");
        assert_eq!(strip_html("Line<br>Next"), "Line\nNext");
        assert_eq!(strip_html("<p>A</p><br/><p>B</p>"), "A\nB");
    }

    #[test]
    fn strip_html_drops_tags_but_keeps_the_text_between_them() {
        assert_eq!(strip_html("a <b>bold</b> c"), "a bold c");
        assert_eq!(strip_html("<span>only</span>"), "only");
        assert_eq!(strip_html("<i><u>deep</u></i>"), "deep");
    }

    #[test]
    fn strip_html_keeps_line_structure_but_drops_blank_lines() {
        assert_eq!(strip_html("<p>One</p><p></p><p>Two</p>"), "One\nTwo");
    }

    #[test]
    fn strip_html_unescapes_the_entities_the_sources_emit() {
        assert_eq!(strip_html("Tom &amp; Jerry"), "Tom & Jerry");
        assert_eq!(strip_html("&quot;quoted&quot;"), "\"quoted\"");
        assert_eq!(strip_html("&apos;x&apos;"), "'x'");
        assert_eq!(strip_html("&lt;tag&gt;"), "<tag>");
        assert_eq!(strip_html("a&nbsp;b"), "a b");
    }

    #[test]
    fn strip_html_decodes_an_entity_exactly_once() {
        // A chain of `.replace` calls decodes twice: "&amp;lt;" went through
        // `&amp;` to become "&lt;" and then through `&lt;` to become "<", which
        // invents markup the source never sent. A single left-to-right pass is
        // the only way to keep the mapping one-to-one.
        assert_eq!(strip_html("&amp;lt;"), "&lt;");
        assert_eq!(strip_html("&amp;amp;"), "&amp;");
        // The same has to hold when the literal is inside a paragraph.
        assert_eq!(strip_html("<p>&amp;lt;script&amp;gt;</p>"), "&lt;script&gt;");
    }

    #[test]
    fn strip_html_decodes_numeric_references() {
        // The long tail of typographic codes would need a table entry each, so
        // they are handled numerically instead.
        assert_eq!(strip_html("&#39;x&#39;"), "'x'");
        assert_eq!(strip_html("a&#8212;b"), "a—b");
        assert_eq!(strip_html("&#x2014;"), "—");
    }

    #[test]
    fn strip_html_decodes_the_typographic_named_entities() {
        assert_eq!(strip_html("a&hellip;b"), "a…b");
        assert_eq!(strip_html("a&mdash;b"), "a—b");
        assert_eq!(strip_html("&ldquo;hi&rdquo;"), "“hi”");
        assert_eq!(strip_html("&laquo;hi&raquo;"), "«hi»");
    }

    #[test]
    fn strip_html_leaves_an_unknown_named_entity_alone() {
        // Nothing is lost by passing it through: the client renders text, and a
        // literal `&copy;` is better than a silently dropped character.
        assert_eq!(strip_html("&copy; 2024"), "&copy; 2024");
    }

    #[test]
    fn strip_html_leaves_a_bare_ampersand_alone() {
        assert_eq!(strip_html("Tom & Jerry"), "Tom & Jerry");
        assert_eq!(strip_html("a & b"), "a & b");
        assert_eq!(strip_html("&notanentity; x"), "&notanentity; x");
    }

    #[test]
    fn strip_html_survives_malformed_markup() {
        // These sources return broken HTML regularly. This is a state machine,
        // not a parser, and it has to terminate and stay sane on anything.
        // An unterminated tag swallows the rest, which is what any
        // tag-stripper does and is the safe direction to fail in. A stray `>`
        // is text, though, and has to survive.
        assert_eq!(strip_html("text <b"), "text");
        assert_eq!(strip_html("<"), "");
        assert_eq!(strip_html("a > b"), "a > b");
        assert_eq!(strip_html("<<>>"), ">");
        assert_eq!(strip_html("серия 3 > серия 2"), "серия 3 > серия 2");
    }

    // ----------------------------------------------------------- human_secs

    #[test]
    fn humansecs_picks_the_largest_sensible_unit() {
        assert_eq!(human_secs(0), "0 с");
        assert_eq!(human_secs(59), "59 с");
        assert_eq!(human_secs(60), "1 мин 0 с");
        assert_eq!(human_secs(3599), "59 мин 59 с");
        assert_eq!(human_secs(3600), "1 ч 0 мин");
        assert_eq!(human_secs(7384), "2 ч 3 мин");
    }

    // --------------------------------------------------------- Failures

    #[test]
    fn two_failures_in_a_row_still_ask_for_the_next_page() {
        let mut f = Failures::new();
        assert_eq!(f.record(), OnError::NextPage);
        assert_eq!(f.record(), OnError::NextPage);
        assert_eq!(f.streak(), 2);
    }

    #[test]
    fn the_third_failure_in_a_row_ends_the_sort() {
        // A source answering 500 to everything must not cost MAX_PAGES
        // retries and a log full of identical lines.
        let mut f = Failures::new();
        f.record();
        f.record();
        assert_eq!(f.record(), OnError::NextSort);
        assert_eq!(f.streak(), MAX_CONSECUTIVE_FAILURES);
    }

    #[test]
    fn a_successful_page_resets_the_run() {
        // Otherwise a long import interleaves one bad page with good ones and
        // abandons every sort after the third blip.
        let mut f = Failures::new();
        f.record();
        f.record();
        f.reset();
        assert_eq!(f.streak(), 0);
        assert_eq!(f.record(), OnError::NextPage);
        assert_eq!(f.record(), OnError::NextPage);
        assert_eq!(f.record(), OnError::NextSort);
    }

    #[test]
    fn every_stay_gives_up_at_the_same_threshold() {
        // The three loaders share one counter, so the behaviour is identical in
        // all of them by construction rather than by three copies of an `if`.
        for length in 1..=MAX_CONSECUTIVE_FAILURES {
            let mut f = Failures::new();
            let mut last = OnError::NextPage;
            for _ in 0..length {
                last = f.record();
            }
            let want = if length >= MAX_CONSECUTIVE_FAILURES {
                OnError::NextSort
            } else {
                OnError::NextPage
            };
            assert_eq!(last, want, "подряд сбоев: {}", length);
        }
    }

    // --------------------------------------------------------- the run flag

    /// A context good enough to satisfy the signature of a run that must not
    /// start. The database file is leaked on purpose: the pool inside the
    /// handle is still open when the temporary path would otherwise be removed.
    #[cfg(test)]
    fn idle_ctx() -> Ctx {
        crate::db::testing::test_ctx()
    }

    #[tokio::test]
    async fn only_one_run_can_be_claimed_at_a_time() {
        let _serial = RUN_FLAG_LOCK.lock().await;
        let first = try_begin_run().expect("первый должен получить флаг");
        assert!(is_running());
        assert!(
            try_begin_run().is_none(),
            "второй претендент не должен получить флаг"
        );
        drop(first);
        assert!(!is_running(), "флаг не освобождён");
        assert!(try_begin_run().is_some(), "после освобождения флаг снова доступен");
    }

    #[tokio::test]
    async fn the_flag_is_released_even_when_a_run_panics() {
        // A panic inside a loader is an ordinary event — one bad row, one
        // unexpected HTTP status. If it left the flag set, the process would
        // never sync again without a restart.
        let _serial = RUN_FLAG_LOCK.lock().await;
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = try_begin_run().expect("флаг");
            panic!("имитация падения внутри загрузчика");
        }));
        assert!(crashed.is_err());
        assert!(!is_running(), "падение оставило флаг занятым");
        assert!(try_begin_run().is_some());
    }

    #[tokio::test]
    async fn a_second_run_is_skipped_while_one_is_in_flight() {
        // The boot pass, the refresh timer and the admin endpoint all call
        // this. Two passes at once walk the same checkpoints and double the
        // request rate against APIs that answer 429 to it.
        let _serial = RUN_FLAG_LOCK.lock().await;
        let _held = try_begin_run().expect("флаг");
        assert!(!run_all(idle_ctx()).await, "второй проход должен быть пропущен");
        assert!(is_running(), "пропущенный проход не должен снимать чужой флаг");
    }

    // ------------------------------------------------ the record of a pass

    /// The guard, exercised directly. A real pass takes hours and talks to three
    /// foreign APIs, so what is under test is the thing around it.
    fn open_tasks(ctx: &Ctx) -> Vec<(String, String, Option<String>)> {
        let conn = ctx.db.conn().expect("соединение");
        let mut stmt = conn
            .prepare("SELECT source, task, last_error FROM sync_state WHERE finished = 0 ORDER BY source, task")
            .expect("запрос");
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("строки");
        rows.flatten().collect()
    }

    fn finish_all(ctx: &Ctx) {
        let conn = ctx.db.conn().expect("соединение");
        conn.execute("UPDATE sync_state SET finished = 1", []).expect("закрыть");
    }

    #[tokio::test]
    async fn a_pass_that_ends_with_open_tasks_says_so() {
        // The message comes from the process-wide abort flag, so a test that
        // sets or clears it concurrently decides what this one asserts — it
        // did, once, and this test read "остановлена по запросу". The crate
        // lock keeps the flag still for the whole test.
        let _serial = RUN_FLAG_LOCK.lock().await;
        clear_abort();
        let ctx = idle_ctx();
        {
            let c = ctx.db.conn().unwrap();
            crate::db::save_checkpoint(&c, "anilist", "sort:ID", 3, 100, false).unwrap();
        }
        {
            let _pass = PassGuard { ctx: ctx.clone() };
            // Still inside the pass: nothing is written yet.
            assert!(open_tasks(&ctx)[0].2.is_none(), "запись сделана в середине прохода");
        }
        let after = open_tasks(&ctx);
        assert_eq!(after.len(), 1);
        assert!(
            after[0].2.as_deref().unwrap_or("").contains("прерван"),
            "причина: {:?}",
            after[0].2
        );
    }

    #[test]
    fn a_pass_that_finished_everything_writes_nothing() {
        // The common case by far: marking 40 000 finished tasks as broken
        // because one of them had an error two hours ago would make the progress
        // page useless.
        let ctx = idle_ctx();
        {
            let c = ctx.db.conn().unwrap();
            crate::db::save_checkpoint(&c, "anilist", "sort:ID", 900, 100, true).unwrap();
            crate::db::save_checkpoint(&c, "kitsu", "sort:ID", 500, 100, true).unwrap();
        }
        {
            let _pass = PassGuard { ctx: ctx.clone() };
        }
        assert!(open_tasks(&ctx).is_empty(), "завершённый проход оставил открытые задачи");
    }

    #[tokio::test]
    async fn an_operator_stop_is_not_reported_as_a_failure() {
        // A multi-hour import stopped on purpose should not leave a red row; the
        // operator knows they stopped it and the log line already says so.
        //
        // The abort flag is process-wide, so this takes the crate lock like the
        // other tests that touch it — otherwise it decides which of the two
        // messages a concurrent pass gets.
        let _serial = RUN_FLAG_LOCK.lock().await;
        let ctx = idle_ctx();
        {
            let c = ctx.db.conn().unwrap();
            crate::db::save_checkpoint(&c, "anilist", "sort:ID", 3, 100, false).unwrap();
        }
        request_abort();
        {
            let _pass = PassGuard { ctx: ctx.clone() };
        }
        clear_abort();
        let after = open_tasks(&ctx);
        assert_eq!(after.len(), 1);
        let reason = after[0].2.as_deref().unwrap_or("");
        assert!(reason.contains("остановлена по запросу"), "причина: {:?}", reason);
        assert!(!reason.contains("прерван"), "причина подана как сбой: {:?}", reason);
    }

    #[tokio::test]
    async fn a_panicking_pass_still_leaves_a_record() {
        // The case this exists for: the flag is released by `Drop` either way, so
        // without the guard the progress page goes from "running" to "idle" with
        // nothing written, and the only trace of the crash was a log line in a
        // process that had already died.
        let _serial = RUN_FLAG_LOCK.lock().await;
        let ctx = idle_ctx();
        {
            let c = ctx.db.conn().unwrap();
            crate::db::save_checkpoint(&c, "shikimori", "order:rating", 7, 100, false).unwrap();
        }
        request_abort();
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _pass = PassGuard { ctx: ctx.clone() };
            clear_abort();
            panic!("имитация падения загрузчика");
        }));
        clear_abort();
        assert!(crashed.is_err());
        let after = open_tasks(&ctx);
        assert_eq!(after.len(), 1, "падение не оставило открытых задач в базе");
        assert!(after[0].2.is_some(), "падение не записало причину");
    }

    #[test]
    fn finishing_the_tasks_first_makes_the_guard_a_no_op() {
        // Both halves in one place: the guard is armed, the pass does its work,
        // and the closing update has nothing to match.
        let ctx = idle_ctx();
        {
            let c = ctx.db.conn().unwrap();
            crate::db::save_checkpoint(&c, "anilist", "sort:ID", 3, 100, false).unwrap();
        }
        {
            let _pass = PassGuard { ctx: ctx.clone() };
            finish_all(&ctx);
        }
        let conn = ctx.db.conn().unwrap();
        let marked: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sync_state WHERE last_error IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(marked, 0, "завершённые задачи получили ошибку");
    }

    #[tokio::test]
    async fn a_run_clears_a_leftover_abort_before_it_starts_anything() {
        // An abort left over from a previous pass would cut the next one short
        // at its first page, and the flag is process-wide, so this is exactly
        // the state a restart is not needed to get into.
        let _serial = RUN_FLAG_LOCK.lock().await;
        request_abort();
        assert!(aborted());

        // `timeout` is how the first poll is taken: `clear_abort` is the first
        // statement of the pass, so it has run by the time the future is
        // dropped, and the pass never gets far enough to touch a source.
        let _ = tokio::time::timeout(
            Duration::from_millis(1),
            run_claimed(idle_ctx()),
        )
        .await;
        assert!(!aborted(), "проход не снял флаг прерывания");
    }
}
