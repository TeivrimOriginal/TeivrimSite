//! Image proxy.
//!
//! Cover art lives on a handful of third-party CDNs. Serving it directly from
//! the client means a Russian visitor hits those hosts for every one of the ~50
//! covers on screen, and the app depends on hosts that rate-limit and change
//! URLs without notice. Proxying gives one cacheable endpoint, one place to
//! enforce an allow-list, and a place to serve a generated placeholder when an
//! upstream image is missing.

use crate::error::{log_warn, ApiError, ApiResult};
use actix_web::{web, HttpRequest, HttpResponse, ResponseError};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Only these hosts may be proxied. Without this the endpoint would be an open
/// relay that anything on the internet could use to reach internal addresses.
const ALLOWED_HOSTS: &[&str] = &[
    "s4.anilist.co",
    "s1.anilist.co",
    "s2.anilist.co",
    "s3.anilist.co",
    "img.anili.st",
    "media.kitsu.app",
    "media.kitsu.io",
    "shikimori.one",
    "cdn.anili.st",
];

const MAX_BYTES: usize = 8 * 1024 * 1024;
const CACHE_TTL: Duration = Duration::from_secs(60 * 60 * 24 * 3);
const CACHE_MAX_ENTRIES: usize = 2_000;

struct Cached {
    body: Vec<u8>,
    content_type: String,
    stored: Instant,
}

pub struct ImageCache(Mutex<HashMap<String, Cached>>);

impl Default for ImageCache {
    fn default() -> Self {
        ImageCache(Mutex::new(HashMap::new()))
    }
}

/// A 2:3 grey card with a glyph, so a missing cover still respects the grid.
const PLACEHOLDER: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 200 300'><rect width='200' height='300' fill='#1b1b20'/><path d='M70 128l30-30 30 30-30 30z' fill='#3a3a45'/><circle cx='100' cy='185' r='14' fill='#3a3a45'/></svg>";

pub async fn proxy(
    cache: web::Data<ImageCache>,
    limiter: web::Data<crate::http::ratelimit::Limiter>,
    req: HttpRequest,
    q: web::Query<std::collections::HashMap<String, String>>,
) -> HttpResponse {
    // A page shows ~50 covers, so the budget has to be generous for a human
    // scrolling but still bounded against someone using it as a hotlink relay.
    let key = crate::http::client_key_from(&req);
    let decision = limiter.check_n(&key, 240);
    if !decision.allowed {
        return HttpResponse::TooManyRequests()
            .insert_header(("retry-after", decision.retry_after.to_string()))
            .content_type("image/svg+xml")
            .body(PLACEHOLDER.to_vec());
    }

    let Some(raw) = q.get("u") else {
        return ApiError::bad("параметр u обязателен").error_response();
    };
    if raw.len() > 2048 {
        return ApiError::bad("слишком длинный URL").error_response();
    }

    let target = match parse_and_authorize(raw) {
        Ok(t) => t,
        Err(e) => return e.error_response(),
    };

    // Only cache successful GETs; anything else is re-fetched next time.
    if let Some(hit) = cache.get(&target) {
        return build(&hit.body, &hit.content_type);
    }

    let client = match client() {
        Ok(c) => c,
        Err(e) => return e.error_response(),
    };

    let response = match client.get(&target).send().await {
        Ok(r) => r,
        Err(e) => {
            log_warn(&format!("[img] не удалось получить {}: {}", target, e));
            return placeholder();
        }
    };

    if !response.status().is_success() {
        log_warn(&format!("[img] {} -> HTTP {}", target, response.status()));
        return placeholder();
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/jpeg")
        .split(';')
        .next()
        .unwrap_or("image/jpeg")
        .trim()
        .to_string();

    // Only image content types are stored, so a redirect to HTML cannot be
    // served back as an image.
    if !content_type.starts_with("image/") {
        return placeholder();
    }

    let bytes = match response.bytes().await {
        Ok(b) => b,
        Err(e) => {
            log_warn(&format!("[img] чтение тела {}: {}", target, e));
            return placeholder();
        }
    };
    if bytes.len() > MAX_BYTES {
        log_warn(&format!("[img] {} слишком большой ({} Б)", target, bytes.len()));
        return placeholder();
    }

    let body = bytes.to_vec();
    cache.put(&target, body.clone(), content_type.clone());
    build(&body, &content_type)
}

fn build(body: &[u8], content_type: &str) -> HttpResponse {
    HttpResponse::Ok()
        .insert_header((actix_web::http::header::CONTENT_TYPE, content_type))
        // Immutable in practice: a given URL keeps pointing at the same image,
        // and a wrong cover is fixed by a new URL, not by mutating this one.
        .insert_header((
            actix_web::http::header::CACHE_CONTROL,
            "public, max-age=604800, immutable",
        ))
        .body(body.to_vec())
}

fn placeholder() -> HttpResponse {
    HttpResponse::Ok()
        .insert_header((
            actix_web::http::header::CONTENT_TYPE,
            "image/svg+xml; charset=utf-8",
        ))
        .insert_header((
            actix_web::http::header::CACHE_CONTROL,
            "public, max-age=3600",
        ))
        .body(PLACEHOLDER.to_vec())
}

/// The host the HTTP client will actually connect to, or `None` if it is not
/// one this endpoint serves.
///
/// The authority is read with the same parser `reqwest` uses instead of by
/// scanning for the first `/`, because the two disagree on inputs an attacker
/// controls. For a special scheme a backslash terminates the authority, so
/// `https://evil.example\@s4.anilist.co/x.jpg` is served by **evil.example** —
/// while a scan for `/` sees the whole `evil.example\@s4.anilist.co`, takes the
/// part after the `@` and reads it as `s4.anilist.co`. That is an allow-list
/// bypass into whatever the deployment can reach, including loopback and the
/// cloud metadata address the list exists to keep out.
///
/// The parsed form is not handed back, only the original string: the client
/// then parses exactly the bytes that were authorised, so there is no second
/// place for the two readings to diverge.
fn authorized_host(decoded: &str) -> Option<String> {
    let url = reqwest::Url::parse(decoded).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    ALLOWED_HOSTS.contains(&host.as_str()).then_some(host)
}

fn parse_and_authorize(raw: &str) -> ApiResult<String> {
    let decoded = percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .map_err(|_| ApiError::bad("некорректный URL"))?
        .into_owned();

    if authorized_host(&decoded).is_none() {
        // One message for "not http(s)", "unparseable" and "not on the list":
        // the caller learns nothing about the allow-list.
        return Err(ApiError::bad("источник изображений не разрешён"));
    }
    Ok(decoded)
}

/// The authority of a URL the way the client will use it: host plus the port
/// when one is spelled out.
///
/// `Url::host_str()` leaves the port off, so a whitelist written as
/// `127.0.0.1:8080` never matches a comparison against it — which is how this
/// function came to refuse every hop, including the legitimate ones. And
/// `reqwest` normalises away a port that is the default for the scheme, so
/// `https://s4.anilist.co:443/x` and `https://s4.anilist.co/x` are the same
/// string here.
fn authority(url: &reqwest::Url) -> Option<String> {
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{}:{}", host, port),
        None => host.to_string(),
    })
}

/// The cap on redirect hops.
///
/// `reqwest` applies ten when it is left to its own `Policy::limit`, and
/// **stops applying any limit at all** to a `Policy::custom` — the closure is
/// handed every hop and is expected to count. The first version of this policy
/// did not, so a host that redirects to itself was followed forever until the
/// connection ran out. Ten matches what the default policy would have done.
const MAX_REDIRECTS: usize = 10;

/// What to do about one hop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redirect {
    /// Allowed, and there is budget left.
    Follow,
    /// Off the allow-list, or not `http(s)`.
    Refused,
    /// Allowed, but [`MAX_REDIRECTS`] have already been followed.
    TooMany,
}

/// The whole decision for one hop, as a pure function.
///
/// One function on purpose. The two halves — is this host allowed, and are there
/// hops left — are both needed before the answer is known, and deciding them in
/// two places is how the count went missing the first time.
pub fn decide(url: &reqwest::Url, hops_so_far: usize, extra: &[String]) -> Redirect {
    if !matches!(url.scheme(), "http" | "https") {
        return Redirect::Refused;
    }
    let Some(a) = authority(url) else { return Redirect::Refused };
    if !ALLOWED_HOSTS.contains(&a.as_str()) && !extra.contains(&a) {
        return Redirect::Refused;
    }
    if hops_so_far >= MAX_REDIRECTS {
        return Redirect::TooMany;
    }
    Redirect::Follow
}

/// How long one image fetch may take in production.
const FETCH_TIMEOUT: Duration = Duration::from_secs(12);

/// Generous enough for ten one-at-a-time hops through a single-threaded loopback
/// server while six hundred other tests are running. See [`build_client`].
///
/// Test-only, and named as such so the dead-code lint in a release build is
/// expected rather than a surprise.
#[cfg(test)]
const CHAIN_TIMEOUT: Duration = Duration::from_secs(60);

fn client() -> ApiResult<reqwest::Client> {
    build_client(&[], FETCH_TIMEOUT)
}

/// `extra` widens the allow-list for the redirect rule only, and exists so a
/// test can point the client at a loopback server. Entries are `host:port`,
/// because that is what [`authority`] compares. Production passes nothing.
///
/// `timeout` is a parameter because the redirect tests walk a chain of
/// one-request-at-a-time round trips through a single-threaded server, and
/// under a fully parallel test run the production twelve seconds is not always
/// enough for ten of them. Making it explicit is cheaper than a test that fails
/// once in twenty runs.
fn build_client(extra: &[String], timeout: Duration) -> ApiResult<reqwest::Client> {
    let extra = extra.to_vec();
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(5))
        .user_agent("anime-db/2.0 (+https://github.com/TeivrimOriginal/TeivrimSite)")
        // The allow-list is only worth anything if it holds for every hop, and
        // the hop count is only worth anything if something keeps it. The
        // default policy would have done both; a custom one has to.
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            match decide(attempt.url(), attempt.previous().len(), &extra) {
                Redirect::Follow => attempt.follow(),
                Redirect::Refused => {
                    log_warn(&format!(
                        "[img] редирект на неразрешённый хост отклонён: {}",
                        attempt.url()
                    ));
                    attempt.stop()
                }
                Redirect::TooMany => {
                    log_warn(&format!(
                        "[img] больше {} редиректов подряд, цепочка прервана: {}",
                        MAX_REDIRECTS,
                        attempt.url()
                    ));
                    attempt.stop()
                }
            }
        }))
        .build()
        .map_err(|e| {
            log_warn(&format!("[img] не удалось создать клиент: {}", e));
            ApiError::internal("image client unavailable")
        })
}

impl ImageCache {
    fn get(&self, key: &str) -> Option<Cached> {
        let mut map = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let hit = map.get(key)?;
        if hit.stored.elapsed() > CACHE_TTL {
            map.remove(key);
            return None;
        }
        Some(Cached {
            body: hit.body.clone(),
            content_type: hit.content_type.clone(),
            stored: hit.stored,
        })
    }

    fn put(&self, key: &str, body: Vec<u8>, content_type: String) {
        let mut map = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if map.len() >= CACHE_MAX_ENTRIES {
            // Cheap eviction: drop the oldest quarter. A precise LRU is not
            // worth the bookkeeping for a cache this size.
            let drop_count = CACHE_MAX_ENTRIES / 4;
            let mut victims: Vec<(String, Instant)> = map
                .iter()
                .map(|(k, v)| (k.clone(), v.stored))
                .collect();
            victims.sort_by_key(|(_, t)| *t);
            for (k, _) in victims.into_iter().take(drop_count) {
                map.remove(&k);
            }
        }
        map.insert(
            key.to_string(),
            Cached {
                body,
                content_type,
                stored: Instant::now(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    fn allowed(raw: &str) -> String {
        parse_and_authorize(raw).unwrap_or_else(|e| panic!("{} отклонён: {}", raw, e))
    }

    fn rejected(raw: &str) {
        match parse_and_authorize(raw) {
            Ok(v) => panic!("{} не должен был пройти (получено {})", raw, v),
            // The message must not enumerate the allow-list.
            Err(e) => assert!(!e.to_string().contains("anilist.co"), "утечка списка хостов"),
        }
    }

    #[test]
    fn the_known_cdns_are_allowed() {
        for host in ["s4.anilist.co", "s1.anilist.co", "img.anili.st", "media.kitsu.app", "shikimori.one"] {
            let url = format!("https://{}/cover.jpg", host);
            assert_eq!(allowed(&url), url);
        }
    }

    #[test]
    fn a_port_in_the_url_is_tolerated() {
        // Some CDNs are reached on a non-default port in a lab setup; the host
        // is what is authorised, not the whole origin.
        let url = "https://media.kitsu.app:443/cover.jpg";
        assert_eq!(allowed(url), url);
    }

    #[test]
    fn the_host_is_matched_case_insensitively() {
        // The frontend sometimes upper-cases a host while building a URL.
        assert!(allowed("https://S4.ANILIST.CO/cover.jpg").starts_with("https://S4"));
    }

    #[test]
    fn an_arbitrary_host_is_refused() {
        // Without this the endpoint is an open relay into the deployment's
        // own network.
        rejected("https://evil.example/cover.jpg");
        rejected("https://localhost:8080/");
        rejected("https://169.254.169.254/latest/meta-data/");
        rejected("https://127.0.0.1/admin");
    }

    #[test]
    fn a_userinfo_trick_cannot_hide_the_real_host() {
        // `https://s4.anilist.co@evil.example/` is served by evil.example, and
        // a naive `split('@')` on the wrong side gets it exactly backwards.
        rejected("https://s4.anilist.co@evil.example/cover.jpg");
    }

    #[test]
    fn a_lookalike_host_is_refused() {
        rejected("https://s4.anilist.co.evil.example/x.jpg");
        rejected("https://evil-s4.anilist.co.example/x.jpg");
        rejected("https://nots4.anilist.co/x.jpg");
    }

    #[test]
    fn a_non_http_scheme_is_refused() {
        // `file://` and `gopher://` are not what an <img> can load anyway.
        rejected("file:///etc/passwd");
        rejected("ftp://s4.anilist.co/x.jpg");
        rejected("javascript:alert(1)");
        rejected("/static/cover.jpg");
        rejected("s4.anilist.co/cover.jpg");
    }

    #[test]
    fn a_percent_encoded_url_is_decoded_before_the_check() {
        // The client percent-encodes the whole target, so the check has to see
        // the decoded host or it authorises nothing at all.
        assert!(allowed("https%3A%2F%2Fs4.anilist.co%2Fcover.jpg").contains("s4.anilist.co"));
        rejected("https%3A%2F%2Fevil.example%2Fx.jpg");
    }

    #[test]
    fn a_percent_encoded_scheme_is_still_checked() {
        // `%68ttps://` decodes to `https://`; the check happens after decoding,
        // so the result is the same as the plain form.
        assert!(allowed("%68ttps://s4.anilist.co/x.jpg").contains("s4.anilist.co"));
    }

    #[test]
    fn a_url_without_a_path_is_still_a_valid_target() {
        assert_eq!(allowed("https://shikimori.one"), "https://shikimori.one");
    }

    // ------------------------------------------- the check and the client

    /// The invariant the allow-list exists to provide: whatever the checker
    /// lets through, the client connects to an allowed host.
    ///
    /// Written as a property over a corpus rather than as one case per trick,
    /// because the previous implementation failed on an input nobody thought
    /// to enumerate. Every accepted URL is re-parsed with `reqwest`'s own
    /// parser — the one that decides where the bytes go — and the two answers
    /// have to be the same host.
    #[test]
    fn an_accepted_url_is_served_by_the_host_that_was_approved() {
        let corpus = [
            // The bypass itself: a backslash ends the authority for http(s), so
            // this is evil.example wearing an allowed host as a disguise.
            "https://evil.example\\@s4.anilist.co/x.jpg",
            "https://s4.anilist.co\\@evil.example/x.jpg",
            "https://evil.example\\s4.anilist.co/x.jpg",
            // Userinfo, in both orders, and with the separators spelled oddly.
            "https://s4.anilist.co@evil.example/x.jpg",
            "https://evil.example@s4.anilist.co/x.jpg",
            "https://s4.anilist.co%40evil.example/x.jpg",
            // Tab and newline are stripped by the URL parser before it looks at
            // the authority, so a host that reads as allowed can be another one.
            "https://s4.anilist.co\t@evil.example/x.jpg",
            "https://ev\til.example/x.jpg",
            // Host-shaped prefixes and suffixes.
            "https://s4.anilist.co.evil.example/x.jpg",
            "https://evil-s4.anilist.co/x.jpg",
            "https://nots4.anilist.co/x.jpg",
            "https://s4.anilist.co:8080/x.jpg",
            "https://[::1]/x.jpg",
            "https://127.0.0.1/x.jpg",
            "https://169.254.169.254/latest/meta-data/",
            "https://localhost:8080/",
            // Schemes and shapes that are not an image fetch at all.
            "file:///etc/passwd",
            "ftp://s4.anilist.co/x.jpg",
            "javascript:alert(1)",
            "https:/\\/s4.anilist.co/x.jpg",
            "https:\\\\s4.anilist.co\\x.jpg",
            "https:////s4.anilist.co/x.jpg",
            "https://s4.anilist.co\\.evil.example/x.jpg",
            "///s4.anilist.co/x.jpg",
            // And the ordinary ones, which must keep working.
            "https://s4.anilist.co/cover.jpg",
            "https://media.kitsu.app/cover.jpg",
            "http://s4.anilist.co/cover.jpg",
        ];
        assert!(corpus.len() >= 20, "корпус сократился: {}", corpus.len());

        for raw in corpus {
            // The property is one-directional: a rejection is always safe, so
            // only an acceptance has to be justified.
            let Ok(ok) = parse_and_authorize(raw) else {
                continue;
            };
            let host = reqwest::Url::parse(&ok)
                .ok()
                .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
                .unwrap_or_else(|| panic!("{}: клиент не смог разобрать принятый URL", raw));
            assert!(
                ALLOWED_HOSTS.contains(&host.as_str()),
                "{}: проверка пропустила, но клиент пойдёт на {}",
                raw,
                host
            );
        }
    }

    #[test]
    fn a_backslash_cannot_smuggle_a_host_past_the_allow_list() {
        // The specific case, spelled out so a regression names itself: the
        // string contains an allowed host and the request would go elsewhere.
        let attack = "https://evil.example\\@s4.anilist.co/x.jpg";
        rejected(attack);
        let real = reqwest::Url::parse(attack).expect("url");
        assert_eq!(real.host_str(), Some("evil.example"), "тест перестал быть атакой");
    }

    // ----------------------------------------------------- the redirect

    #[test]
    fn a_redirect_off_the_allow_list_is_refused() {
        for target in [
            "http://169.254.169.254/latest/meta-data/",
            "http://127.0.0.1:8080/",
            "https://evil.example/x.jpg",
            "file:///etc/passwd",
            "https://s4.anilist.co.evil.example/x.jpg",
        ] {
            let url = reqwest::Url::parse(target).expect(target);
            assert_eq!(decide(&url, 0, &[]), Redirect::Refused, "{} не должен быть разрешён", target);
        }
    }

    #[test]
    fn a_redirect_inside_the_allow_list_is_followed() {
        // CDNs do redirect between their own hosts, so this has to keep
        // working or every cover that 302s turns into a placeholder.
        for target in [
            "https://s4.anilist.co/cover.jpg",
            "https://media.kitsu.app/media/x.jpg",
        ] {
            let url = reqwest::Url::parse(target).expect(target);
            assert_eq!(decide(&url, 0, &[]), Redirect::Follow, "{} должен быть разрешён", target);
        }
    }

    #[test]
    fn the_hop_budget_runs_out_and_the_host_does_not_get_a_second_look() {
        // The two answers are separate on purpose: "off the list" is a mistake
        // worth logging as one, and "we have had enough" is not. But an allowed
        // host cannot buy extra hops by being allowed.
        let url = reqwest::Url::parse("https://s4.anilist.co/cover.jpg").expect("url");
        assert_eq!(decide(&url, MAX_REDIRECTS - 1, &[]), Redirect::Follow);
        assert_eq!(decide(&url, MAX_REDIRECTS, &[]), Redirect::TooMany);
        assert_eq!(decide(&url, MAX_REDIRECTS + 5, &[]), Redirect::TooMany);
        // And a host that is not allowed is refused whatever the budget says.
        let bad = reqwest::Url::parse("https://evil.example/x.jpg").expect("url");
        assert_eq!(decide(&bad, 0, &[]), Redirect::Refused);
        assert_eq!(decide(&bad, 99, &[]), Redirect::Refused);
    }

    #[test]
    fn a_default_port_is_the_same_address_and_a_strange_one_is_not() {
        // `reqwest` drops a port that is the default for the scheme, so the
        // common spelling has to keep matching; an explicit non-default port on
        // a listed host has to stop, which is the stricter of the two and the
        // one the list is able to live with.
        for target in [
            "https://media.kitsu.app:443/x.jpg",
            "http://s4.anilist.co:80/x.jpg",
        ] {
            let url = reqwest::Url::parse(target).expect(target);
            assert_eq!(decide(&url, 0, &[]), Redirect::Follow, "{} должен быть разрешён", target);
        }
        let odd = reqwest::Url::parse("https://s4.anilist.co:8443/x.jpg").expect("url");
        assert_eq!(decide(&odd, 0, &[]), Redirect::Refused, "нестандартный порт на разрешённом хосте");
    }

    #[test]
    fn an_extra_entry_names_a_host_and_a_port_together() {
        // A whitelist of bare hosts would let any port on them through, and a
        // whitelist of `host:port` compared against `host_str()` matches nothing
        // at all — which is what this rule got wrong first.
        let url = reqwest::Url::parse("http://127.0.0.1:8080/x.png").expect("url");
        assert_eq!(decide(&url, 0, &[]), Redirect::Refused, "loopback разрешён без записи");
        assert_eq!(decide(&url, 0, &["127.0.0.1".to_string()]), Redirect::Refused, "запись без порта");
        assert_eq!(decide(&url, 0, &["127.0.0.1:8080".to_string()]), Redirect::Follow);
        assert_eq!(decide(&url, 0, &["127.0.0.1:9090".to_string()]), Redirect::Refused, "чужой порт");
    }

    /// End to end: a server on the allow-list redirects to a server that is
    /// not, and the second one is never reached.
    #[tokio::test]
    async fn a_permitted_host_cannot_redirect_the_proxy_off_the_list() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        // The target that must never be read.
        let secret = TcpListener::bind("127.0.0.1:0").expect("bind secret");
        let secret_port = secret.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = secret.accept() {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n\r\nSECRET");
            }
        });

        // The allowed host, which redirects to it.
        let cdn = TcpListener::bind("127.0.0.1:0").expect("bind cdn");
        let cdn_port = cdn.local_addr().unwrap().port();
        let location = format!("http://127.0.0.1:{}/x.png", secret_port);
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = cdn.accept() {
                let _ = s.read(&mut [0u8; 256]);
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\n\r\n",
                        location
                    )
                    .as_bytes(),
                );
            }
        });

        let client = build_client(&[format!("127.0.0.1:{}", cdn_port)], FETCH_TIMEOUT).expect("client");
        let res = client
            .get(format!("http://127.0.0.1:{}/cover.png", cdn_port))
            .send()
            .await
            .expect("send");

        // Stopped at the redirect: the 302 itself, not the image behind it.
        assert_eq!(res.status().as_u16(), 302, "редирект был пройден");
        assert_eq!(res.url().port(), Some(cdn_port), "ответ пришёл не с CDN");
    }

    /// Answers every request on one accepted socket until the client closes it.
    ///
    /// A redirect chain reuses its connection, so handling one request per
    /// accepted socket forces `reqwest` to reconnect between every hop. Ten
    /// reconnects through a loopback listener while six hundred other tests run
    /// is enough to make this test time out sometimes, which is a property of
    /// the test rather than of the code.
    fn serve_one_connection(
        listener: std::net::TcpListener,
        served: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        reply: impl Fn() -> String + Send + 'static,
    ) {
        let Ok((mut sock, _)) = listener.accept() else { return };
        loop {
            let mut buf = [0u8; 1024];
            let Ok(read) = sock.read(&mut buf) else { return };
            if read == 0 {
                return;
            }
            served.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let response = reply();
            if sock.write_all(response.as_bytes()).is_err() || sock.flush().is_err() {
                return;
            }
        }
    }

    /// A chain of allowed hosts is followed, and the length is still bounded.
    ///
    /// The policy checks every hop, so a legitimate CDN that redirects a few
    /// times must keep working — otherwise every cover behind a redirect chain
    /// becomes a placeholder. The bound is [`MAX_REDIRECTS`], and the loop test
    /// below is where that is pinned.
    #[tokio::test]
    async fn a_chain_of_allowed_hops_is_followed() {
        use std::net::TcpListener;

        const HOPS: usize = 8;
        // Bind them all first: a handler has to know the address of the *next*
        // hop, and that is not known until every port exists.
        let listeners: Vec<TcpListener> = (0..HOPS)
            .map(|_| TcpListener::bind("127.0.0.1:0").expect("bind"))
            .collect();
        let ports: Vec<u16> = listeners.iter().map(|l| l.local_addr().unwrap().port()).collect();
        for (i, listener) in listeners.into_iter().enumerate() {
            let next = if i + 1 < ports.len() { Some(ports[i + 1]) } else { None };
            std::thread::spawn(move || {
                serve_one_connection(listener, Arc::new(AtomicUsize::new(0)), move || match next {
                    Some(p) => format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/x.png\r\nContent-Length: 0\r\n\r\n",
                        p
                    ),
                    None => "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 5\r\n\r\nIMAGE".to_string(),
                });
            });
        }

        let client = build_client(
            &ports.iter().map(|p| format!("127.0.0.1:{}", p)).collect::<Vec<String>>(),
            CHAIN_TIMEOUT,
        )
        .expect("client");
        let res = client
            .get(format!("http://127.0.0.1:{}/start.png", ports[0]))
            .send()
            .await
            .expect("send");
        assert_eq!(res.status().as_u16(), 200, "цепочка разрешённых хопов не пройдена");
        assert_eq!(res.text().await.unwrap(), "IMAGE");
    }

    /// One hop too many, and the chain stops rather than running forever.
    #[tokio::test]
    async fn a_redirect_loop_of_allowed_hosts_stops_at_the_limit() {
        use std::net::TcpListener;

        // A host that redirects to itself: an infinite chain made entirely of
        // allowed hops, which is the shape a misconfigured CDN produces. Every
        // hop passes the host rule, so only the budget can stop it.
        let server = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = server.local_addr().unwrap().port();
        let served = Arc::new(AtomicUsize::new(0));
        let counter = served.clone();
        let location = format!("http://127.0.0.1:{}/again.png", port);
        std::thread::spawn(move || {
            // Far more hops than the budget allows, so a chain that ran away
            // would be caught here rather than hanging the test.
            serve_one_connection(server, counter, move || {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\n\r\n",
                    location
                )
            });
        });

        let client = build_client(&[format!("127.0.0.1:{}", port)], CHAIN_TIMEOUT).expect("client");
        // The point is that this returns at all: without a limit it would keep
        // asking forever.
        let res = client
            .get(format!("http://127.0.0.1:{}/start.png", port))
            .send()
            .await
            .expect("send");
        assert_eq!(res.status().as_u16(), 302, "редирект был пройден до конца");
        // Exactly the budget, and no more: `Policy::custom` replaced a policy
        // that used to cap the chain, and this is what puts the cap back.
        let hops = served.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(hops, MAX_REDIRECTS, "хопов: {}", hops);
    }

    // ---------------------------------------------------------- the cache

    #[test]
    fn the_cache_round_trips_a_body() {
        let c = ImageCache::default();
        assert!(c.get("k").is_none());
        c.put("k", b"bytes".to_vec(), "image/png".to_string());
        let hit = c.get("k").unwrap();
        assert_eq!(hit.body, b"bytes".to_vec());
        assert_eq!(hit.content_type, "image/png");
    }

    #[test]
    fn the_cache_forgets_a_stale_entry() {
        // A cover that changed upstream must not be served for three days.
        let c = ImageCache::default();
        c.put("k", b"old".to_vec(), "image/jpeg".to_string());
        {
            let mut map = c.0.lock().unwrap();
            let entry = map.get_mut("k").unwrap();
            entry.stored = Instant::now() - CACHE_TTL - std::time::Duration::from_secs(1);
        }
        assert!(c.get("k").is_none());
        let map = c.0.lock().unwrap();
        assert!(!map.contains_key("k"), "протухшая запись должна быть удалена");
    }

    #[test]
    fn the_cache_evicts_when_it_is_full() {
        // A precise LRU is not worth the bookkeeping, but the map must still
        // stay bounded.
        let c = ImageCache::default();
        for i in 0..CACHE_MAX_ENTRIES + 10 {
            c.put(&format!("k{}", i), vec![0u8; 1], "image/jpeg".to_string());
        }
        let map = c.0.lock().unwrap();
        assert!(
            map.len() <= CACHE_MAX_ENTRIES,
            "кэш вырос до {} записей",
            map.len()
        );
    }

    #[test]
    fn the_placeholder_is_a_valid_svg() {
        // It is served with an image content type, so it has to be one.
        let s = std::str::from_utf8(PLACEHOLDER).unwrap();
        assert!(s.starts_with("<svg"));
        assert!(s.ends_with("</svg>"));
    }
}
