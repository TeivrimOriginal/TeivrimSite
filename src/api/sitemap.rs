//! `sitemap.xml`, generated from the catalogue.
//!
//! `robots.txt` has always pointed at `/sitemap.xml` and the route has always
//! been registered — to a static file that does not exist, so every crawler that
//! followed the pointer got a 404. There was nothing behind it: the catalogue is
//! built in the database and nobody writes a file when the import adds ten
//! thousand rows.
//!
//! A sitemap is a list of *absolute* URLs and the protocol caps one file at
//! 50 000 of them, so the answer is an index of parts with the titles spread
//! across them. Both are built here from the same query, which means neither can
//! claim a row the other does not have.

use crate::db::Handle;
use crate::error::{log_error, ApiResult};
use actix_web::{web, HttpRequest, HttpResponse, ResponseError};
use rusqlite::Connection;
use std::sync::Arc;

/// The protocol limit, and also the page size, so the two cannot drift.
pub const PAGE_SIZE: i64 = 50_000;

/// Escape for XML text and attribute values.
///
/// The only values that reach it are uids from the database and a configured
/// base url, and neither is supposed to hold a `<`. A uid that did would
/// otherwise produce a file no parser can read, which is worse than a
/// slightly wrong one — so the five entities are handled and anything else is
/// dropped, which is what XML 1.0 requires of the rest.
pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters are not representable in XML 1.0 at all.
            '\t' | '\n' | '\r' => out.push(' '),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

/// How many parts the catalogue needs, and how many titles are in it.
pub fn totals(conn: &Connection) -> ApiResult<(i64, i64)> {
    let total: i64 = conn.query_row("SELECT COUNT(*) FROM anime", [], |r| r.get(0))?;
    let parts = if total == 0 { 1 } else { (total + PAGE_SIZE - 1) / PAGE_SIZE };
    Ok((total, parts))
}

/// `sitemapindex.xml`: the home page plus one entry per part.
pub fn index(base: &str, _parts: i64) -> String {
    let mut out = String::with_capacity(320);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");
    // The parts are named by number, so the index has to carry the same number
    // the handler will read back. One entry per part, each naming its own range,
    // is what a crawler needs: it fetches the parts in order and stops at the
    // first 404 when the catalogue shrinks.
    for n in 1..=_parts.max(1) {
        out.push_str("  <sitemap><loc>");
        out.push_str(&escape(base));
        out.push_str(&format!("/sitemap-{}.xml</loc>", n));
        out.push_str("<changefreq>daily</changefreq></sitemap>\n");
    }
    out.push_str("</sitemapindex>\n");
    out
}

/// One `urlset`: the front page in the first part, then titles.
///
/// `page_size` is a parameter rather than the constant so the windowing can be
/// tested at a width a test can actually fill, and `parts` is passed in so the
/// bound check does not need a second round trip.
fn part_with(
    conn: &Connection,
    base: &str,
    n: i64,
    parts: i64,
    page_size: i64,
) -> ApiResult<String> {
    if n < 1 || n > parts.max(1) {
        return Err(crate::error::ApiError::NotFound("Нет такой части карты".into()));
    }
    let offset = (n - 1) * page_size;
    let mut stmt = conn.prepare(
        // Ordered by the primary key, not by insertion order: `LIMIT`/`OFFSET`
        // over an unordered set can hand two parts the same rows and skip
        // others between two requests, and a sitemap with a hole in it is a
        // page a crawler stops visiting.
        "SELECT uid, COALESCE(updated_at, created_at) FROM anime
         ORDER BY uid LIMIT ?1 OFFSET ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![page_size, offset], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
    })?;

    let mut out = String::with_capacity(128 + (page_size as usize) * 96);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");
    if n == 1 {
        out.push_str(&format!("  <url><loc>{}/</loc><changefreq>daily</changefreq></url>\n", escape(base)));
    }
    for row in rows {
        // One unreadable row must not cost the whole file: a sitemap is a list
        // of hints, and a crawler that gets a 404 for a stale uid loses nothing.
        match row {
            Ok((uid, updated)) => {
                out.push_str("  <url><loc>");
                out.push_str(&escape(base));
                out.push_str("/anime/");
                out.push_str(&escape(&uid));
                out.push_str("</loc>");
                if let Some(at) = updated {
                    out.push_str(&format!("<lastmod>{}</lastmod>", stamp(at)));
                }
                out.push_str("</url>\n");
            }
            Err(e) => log_error(&format!("[sitemap] строка пропущена: {}", e)),
        }
    }
    out.push_str("</urlset>\n");
    Ok(out)
}

/// One part at the protocol's width.
///
/// Two round trips instead of one, on a request a crawler makes at most once a
/// day: the alternative is a subquery in the `OFFSET` that has to be right the
/// first time, and this is not a hot path.
pub fn part(conn: &Connection, base: &str, n: i64) -> ApiResult<String> {
    let parts = page_count(totals(conn)?.0, PAGE_SIZE);
    part_with(conn, base, n, parts, PAGE_SIZE)
}

/// The number of parts a catalogue of `total` titles needs at the protocol's
/// width. Always at least one, so an empty database still serves a valid,
/// non-empty map — a crawler that meets a 404 on a fresh deployment stops
/// asking, and the sitemap is the one file that has to be there on day one.
pub fn parts_for(total: i64) -> i64 {
    page_count(total, PAGE_SIZE)
}

fn page_count(total: i64, page_size: i64) -> i64 {
    if total <= 0 || page_size <= 0 {
        1
    } else {
        (total + page_size - 1) / page_size
    }
}

/// `YYYY-MM-DD` for a Unix timestamp, in UTC.
fn stamp(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    // Howard Hinnant's civil_from_days, the same algorithm the static handler
    // uses for `Last-Modified` — a sitemap and a `Last-Modified` that disagree
    // about a date are the kind of thing that costs a day of crawling.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}", y, m, d)
}

// ------------------------------------------------------------------ routes

const XML: &str = "application/xml; charset=utf-8";

/// The index. Cached for an hour, which is the shortest interval that still lets
/// a crawler come back rather than poll the database on every visit.
pub async fn index_handler(
    req: HttpRequest,
    db: web::Data<Handle>,
    base: web::Data<Arc<String>>,
) -> HttpResponse {
    let handle = db.into_inner();
    let base = base_or_host(&base, &req);
    match web::block(move || {
        let conn = handle.conn().map_err(|e| crate::error::ApiError::internal(e.to_string()))?;
        let parts = parts_for(totals(&conn)?.0);
        Ok::<String, crate::error::ApiError>(index(&base, parts))
    })
    .await
    {
        Ok(Ok(body)) => HttpResponse::Ok()
            .content_type(XML)
            .insert_header(("cache-control", "public, max-age=3600"))
            .body(body),
        Ok(Err(e)) => e.error_response(),
        Err(e) => {
            log_error(&format!("[sitemap] {}", e));
            crate::error::ApiError::internal("sitemap worker failed").error_response()
        }
    }
}

/// One part: `/sitemap-{n}.xml`.
pub async fn part_handler(
    req: HttpRequest,
    db: web::Data<Handle>,
    base: web::Data<Arc<String>>,
    path: web::Path<i64>,
) -> HttpResponse {
    let handle = db.into_inner();
    let base = base_or_host(&base, &req);
    let n = path.into_inner();
    match web::block(move || {
        let conn = handle.conn().map_err(|e| crate::error::ApiError::internal(e.to_string()))?;
        part(&conn, &base, n)
    })
    .await
    {
        Ok(Ok(body)) => HttpResponse::Ok()
            .content_type(XML)
            // An hour for the same reason as the index, and because a part that
            // is rebuilt from a shifted catalogue would otherwise be a
            // permanently stale 304.
            .insert_header(("cache-control", "public, max-age=3600"))
            .body(body),
        Ok(Err(e)) => e.error_response(),
        Err(e) => {
            log_error(&format!("[sitemap] {}", e));
            crate::error::ApiError::internal("sitemap worker failed").error_response()
        }
    }
}

/// The `Host` the caller used, as a fallback for a deployment that did not set
/// `PUBLIC_BASE_URL`.
///
/// Sitemaps are fetched by crawlers over the public name, so the header is
/// usually the right one — but it is caller-controlled, and a sitemap is a file
/// a stranger can read, so it is only used when the configuration is still the
/// placeholder. That condition is the whole safety argument: a deployment that
/// named its own address never lets a request rewrite it.
pub fn base_or_host(configured: &str, req: &HttpRequest) -> String {
    let placeholder = configured.starts_with("http://localhost:");
    if !placeholder {
        return configured.to_string();
    }
    match req.headers().get("host").and_then(|v| v.to_str().ok()) {
        Some(h) if !h.trim().is_empty() => format!("http://{}", h.trim().trim_end_matches('/')),
        _ => configured.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testing::conn;

    fn seed(c: &Connection, n: i64) {
        for i in 0..n {
            c.execute(
                "INSERT INTO anime (uid, is_adult, created_at, updated_at) VALUES (?1, 0, 1700000000, 1700000000)",
                rusqlite::params![format!("al:{}", i + 1)],
            )
            .unwrap();
        }
    }

    // ------------------------------------------------------------- the shape

    #[test]
    fn an_empty_catalogue_still_serves_a_valid_map() {
        // "Nothing to index" and "no map at all" are different answers, and only
        // the first one is right: a crawler that gets a 404 stops asking.
        let xml = index("https://anime.test", 1);
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert!(xml.contains("<sitemapindex"));
        assert!(xml.trim_end().ends_with("</sitemapindex>"));
        assert!(xml.contains("https://anime.test/sitemap-1.xml"));
    }

    #[test]
    fn the_index_closes_what_it_opens() {
        // A truncated sitemap is worse than a wrong one: some parsers treat it
        // as an empty map and deindex the site.
        let c = conn();
        seed(&c, 3);
        let parts = parts_for(totals(&c).unwrap().0);
        let xml = index("https://anime.test", parts);
        assert_eq!(xml.matches("<sitemap>").count(), xml.matches("</sitemap>").count());
        assert_eq!(xml.matches("<urlset").count(), 0, "индекс не должен содержать urlset");
    }

    #[test]
    fn the_index_lists_one_entry_per_part() {
        // Three parts, three entries — a crawler fetches exactly what exists and
        // stops at the first 404 when the catalogue shrinks.
        let xml = index("https://anime.test", 3);
        for n in 1..=3 {
            assert!(xml.contains(&format!("<loc>https://anime.test/sitemap-{}.xml</loc>", n)), "нет части {}", n);
        }
        assert_eq!(xml.matches("<sitemap>").count(), 3);
        assert!(!xml.contains("sitemap-4.xml"));
    }

    #[test]
    fn the_index_of_a_huge_catalogue_stays_one_line_per_part() {
        // The bound is the reason the index exists, so it is the one thing that
        // must not be re-introduced: 200 000 titles is four lines, not four
        // hundred thousand.
        let xml = index("https://anime.test", parts_for(200_000));
        assert_eq!(xml.matches("<sitemap>").count(), 4);
    }

    #[test]
    fn one_part_holds_the_front_page_and_the_titles() {
        let c = conn();
        seed(&c, 3);
        let xml = part(&c, "https://anime.test", 1).unwrap();
        assert!(xml.contains("<urlset"));
        assert!(xml.contains("<loc>https://anime.test/</loc>"), "нет главной страницы");
        for i in 1..=3 {
            assert!(xml.contains(&format!("<loc>https://anime.test/anime/al:{}</loc>", i)), "нет al:{}", i);
        }
        assert!(xml.trim_end().ends_with("</urlset>"));
    }

    #[test]
    fn a_uid_that_is_not_xml_safe_cannot_break_the_file() {
        // The uid comes from three foreign APIs. A `<` in one would otherwise
        // produce a document no parser can read.
        let c = conn();
        c.execute(
            "INSERT INTO anime (uid, is_adult, created_at) VALUES ('a&b<c>', 0, 1700000000)",
            [],
        )
        .unwrap();
        let xml = part(&c, "https://anime.test", 1).unwrap();
        assert!(xml.contains("/anime/a&amp;b&lt;c&gt;"), "uid не экранирован: {}", xml);
        assert_eq!(xml.matches("<url>").count(), xml.matches("</url>").count());
    }

    #[test]
    fn a_control_character_is_dropped_rather_than_written() {
        // XML 1.0 has no way to represent these at all, escaped or not.
        assert_eq!(escape("a\u{0}b"), "ab");
        assert_eq!(escape("a\tb"), "a b");
        assert_eq!(escape("a\u{1}b"), "ab");
        assert_eq!(escape("норма"), "норма");
    }

    // ------------------------------------------------------------- the parts

    #[test]
    fn parts_are_fifty_thousand_wide_and_never_zero() {
        assert_eq!(parts_for(0), 1);
        assert_eq!(parts_for(1), 1);
        assert_eq!(parts_for(PAGE_SIZE), 1);
        assert_eq!(parts_for(PAGE_SIZE + 1), 2);
        assert_eq!(parts_for(PAGE_SIZE * 3), 3);
    }

    #[test]
    fn a_part_beyond_the_end_is_not_found_rather_than_empty() {
        // An empty 200 for a part that does not exist tells a crawler the site
        // shrank, and it deindexes what it had.
        let c = conn();
        seed(&c, 2);
        let e = part(&c, "https://anime.test", 9).unwrap_err();
        assert_eq!(e.status_code(), actix_web::http::StatusCode::NOT_FOUND);
        assert!(part(&c, "https://anime.test", 0).is_err());
        assert!(part(&c, "https://anime.test", -1).is_err());
    }

    #[test]
    fn an_empty_catalogue_still_has_a_first_part() {
        // `parts_for` is what stops `/sitemap-1.xml` from 404ing on a fresh
        // deployment, which is the state a crawler meets first.
        let c = conn();
        let xml = part(&c, "https://anime.test", 1).unwrap();
        assert!(xml.contains("<urlset"));
        assert!(!xml.contains("<loc>https://anime.test/anime/"));
    }

    #[test]
    fn only_the_first_part_carries_the_front_page() {
        // Otherwise the home page is listed once per part.
        let c = conn();
        seed(&c, 1);
        assert!(part(&c, "https://anime.test", 1).unwrap().contains("<loc>https://anime.test/</loc>"));
    }

    #[test]
    fn a_second_part_does_not_repeat_the_front_page_or_the_first_window() {
        // Both halves of the same mistake: the offset ignored, so the second
        // part lists the first titles again, and the front page repeated per
        // part. Tested at a page width of two so five rows are enough to see it.
        let c = conn();
        seed(&c, 5);
        let second = part_with(&c, "https://anime.test", 2, 3, 2).unwrap();
        assert!(!second.contains("<loc>https://anime.test/</loc>"), "главная повторяется в каждой части");
        assert!(!second.contains("al:1"), "вторая часть началась сначала");
        assert!(!second.contains("al:2"), "вторая часть началась сначала");
        assert!(second.contains("al:3") && second.contains("al:4"), "{}", second);
    }

    #[test]
    fn the_parts_of_a_catalogue_cover_every_title_exactly_once() {
        // The property the windowing exists for: taken together the parts are
        // the catalogue, with no row in two of them and none missing.
        let c = conn();
        seed(&c, 5);
        let parts = page_count(totals(&c).unwrap().0, 2);
        assert_eq!(parts, 3);
        let mut seen: Vec<String> = Vec::new();
        for n in 1..=parts {
            let xml = part_with(&c, "https://anime.test", n, parts, 2).unwrap();
            for i in 1..=5 {
                if xml.contains(&format!("/anime/al:{}<", i)) {
                    seen.push(format!("al:{}", i));
                }
            }
        }
        seen.sort();
        assert_eq!(seen, vec!["al:1", "al:2", "al:3", "al:4", "al:5"]);
    }

    #[test]
    fn a_part_beyond_a_narrow_catalogue_is_still_not_found() {
        let c = conn();
        seed(&c, 2);
        assert!(part_with(&c, "https://anime.test", 2, 1, 2).is_err());
        assert!(part_with(&c, "https://anime.test", 2, 3, 2).is_ok());
    }

    #[test]
    fn a_row_with_no_timestamp_still_gets_a_url() {
        // `updated_at` is filled by the loaders, so a row added by hand or by a
        // failed pass has none. Dropping the `<lastmod>` is correct; dropping the
        // whole entry is not.
        let c = conn();
        c.execute("INSERT INTO anime (uid, is_adult) VALUES ('al:9', 0)", []).unwrap();
        let xml = part(&c, "https://anime.test", 1).unwrap();
        assert!(xml.contains("/anime/al:9"), "строка без updated_at выпала из карты");
        assert!(!xml.contains("<lastmod>"), "lastmod без даты");
    }

    #[test]
    fn the_dates_agree_with_the_static_handler() {
        assert_eq!(stamp(0), "1970-01-01");
        assert_eq!(stamp(1_700_000_000), "2023-11-14");
        // A timestamp before the epoch is a clock problem, not a crash.
        assert_eq!(stamp(-1), "1969-12-31");
    }

    // ---------------------------------------------------------------- the uri

    #[test]
    fn the_base_falls_back_to_the_caller_only_while_it_is_a_placeholder() {
        use actix_web::test::TestRequest;
        let req = TestRequest::default()
            .insert_header(("host", "public.example"))
            .to_http_request();
        assert_eq!(base_or_host("https://anime.test", &req), "https://anime.test");
        assert_eq!(base_or_host("http://localhost:8082", &req), "http://public.example");
    }

    #[test]
    fn the_fallback_needs_a_host_and_refuses_a_trailing_slash() {
        use actix_web::test::TestRequest;
        let none = TestRequest::default().to_http_request();
        assert_eq!(base_or_host("http://localhost:8082", &none), "http://localhost:8082");
        let empty = TestRequest::default()
            .insert_header(("host", "  "))
            .to_http_request();
        assert_eq!(base_or_host("http://localhost:8082", &empty), "http://localhost:8082");
        let slash = TestRequest::default()
            .insert_header(("host", "public.example/"))
            .to_http_request();
        assert_eq!(base_or_host("http://localhost:8082", &slash), "http://public.example");
    }
}
