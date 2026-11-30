//! A small HTML reader for the page collector.
//!
//! This is not a browser and makes no attempt to be one. It has exactly the
//! features the collector needs: walk tags and text, read `meta`/`title`, and
//! collect links. A dependency on a full HTML crate would buy nothing here, and
//! the project deliberately keeps its dependency list short.
//!
//! The one thing it does not do on its own is decide where a link may lead.
//! [`safe_http_url`] and [`host_allowed`] are the same functions the collector
//! uses before fetching, so a link cannot be accepted by the parser and then
//! rejected — or worse, reinterpreted — by the client.

use reqwest::Url;
use serde::{Deserialize, Serialize};

/// A tag or a piece of visible text. Comments, doctypes and raw-element bodies
/// are dropped by [`tokenize`] rather than handed to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Start {
        name: String,
        attrs: Vec<(String, String)>,
        /// True for void elements and explicit `<x/>`.
        self_closing: bool,
    },
    End(String),
    Text(String),
}

/// Elements whose content is not page text. Their whole subtree, not just the
/// opening tag, is skipped: JavaScript frequently contains strings that look
/// like markup or links, and following one would send the collector somewhere
/// the page never linked.
const RAW_TEXT: &[&str] = &["script", "style", "noscript", "template", "svg"];
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
    "source", "track", "wbr",
];
const MAX_TEXT_CHARS: usize = 64_000;
const MAX_LINKS: usize = 500;
const MAX_IMAGES: usize = 100;
const MAX_HEADINGS: usize = 40;

/// The structured result of reading one page.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PageDocument {
    pub title: Option<String>,
    pub description: Option<String>,
    pub lang: Option<String>,
    pub canonical: Option<String>,
    pub headings: Vec<String>,
    pub text: String,
    pub links: Vec<Link>,
    pub images: Vec<String>,
}

/// A hyperlink found on a page, already resolved into an absolute URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub url: String,
    pub text: String,
}

/// Splits HTML into the tags and text the collector cares about.
///
/// Unknown tags are kept as ordinary elements: a site adding `<article>` must
/// not make its text disappear. Attribute names are lowercased, as HTML itself
/// does, and entities are decoded in both text and attribute values.
pub fn tokenize(input: &str) -> Vec<Token> {
    let b = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            let start = i;
            while i < b.len() && b[i] != b'<' {
                i += 1;
            }
            let text = decode_entities(&String::from_utf8_lossy(&b[start..i]));
            if !text.is_empty() {
                out.push(Token::Text(text));
            }
            continue;
        }

        // Comments and declarations end at their own delimiter, not at the
        // first `>`: a comment may legitimately contain that character.
        if starts_with_ci(b, i, "<!--") {
            match find_bytes(b, i + 4, b"-->") {
                Some(end) => i = end + 3,
                None => break,
            }
            continue;
        }
        if i + 1 < b.len() && (b[i + 1] == b'!' || b[i + 1] == b'?') {
            match find_byte(b, i + 2, b'>') {
                Some(end) => i = end + 1,
                None => break,
            }
            continue;
        }

        if i + 1 < b.len() && b[i + 1] == b'/' {
            let mut j = i + 2;
            while j < b.len() && is_name_byte(b[j]) {
                j += 1;
            }
            let name = ascii_lower(&b[i + 2..j]);
            i = find_byte(b, j, b'>').map_or(b.len(), |end| end + 1);
            if !name.is_empty() {
                out.push(Token::End(name));
            }
            continue;
        }

        let mut j = i + 1;
        while j < b.len() && is_name_byte(b[j]) {
            j += 1;
        }
        if j == i + 1 {
            // A bare `<` in text is not the start of a tag.
            out.push(Token::Text("<".to_string()));
            i += 1;
            continue;
        }
        let name = ascii_lower(&b[i + 1..j]);
        let (attrs, self_closing, next) = read_attrs(b, j);
        j = next;

        let void = VOID.contains(&name.as_str());
        if !void && !self_closing && RAW_TEXT.contains(&name.as_str()) {
            i = find_close(b, j, &name).unwrap_or(b.len());
            continue;
        }
        out.push(Token::Start {
            name,
            attrs,
            self_closing: void || self_closing,
        });
        i = j;
    }
    out
}

fn read_attrs(b: &[u8], mut i: usize) -> (Vec<(String, String)>, bool, usize) {
    let mut attrs = Vec::new();
    let mut self_closing = false;
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if b[i] == b'>' {
            i += 1;
            break;
        }
        if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'>' {
            self_closing = true;
            i += 2;
            break;
        }

        let start = i;
        while i < b.len()
            && !b[i].is_ascii_whitespace()
            && b[i] != b'='
            && b[i] != b'>'
            && b[i] != b'/'
        {
            i += 1;
        }
        if start == i {
            i += 1;
            continue;
        }
        let key = ascii_lower(&b[start..i]);
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let quote = b[i];
                i += 1;
                let value_start = i;
                while i < b.len() && b[i] != quote {
                    i += 1;
                }
                value = decode_entities(&String::from_utf8_lossy(&b[value_start..i]));
                i = (i + 1).min(b.len());
            } else {
                let value_start = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                    i += 1;
                }
                value = decode_entities(&String::from_utf8_lossy(&b[value_start..i]));
            }
        }
        attrs.push((key, value));
    }
    (attrs, self_closing, i)
}

fn find_close(b: &[u8], from: usize, name: &str) -> Option<usize> {
    let mut i = from;
    while let Some(at) = find_byte(b, i, b'<') {
        let mut j = at + 1;
        if j >= b.len() || b[j] != b'/' {
            i = at + 1;
            continue;
        }
        j += 1;
        let start = j;
        while j < b.len() && is_name_byte(b[j]) {
            j += 1;
        }
        if ascii_lower(&b[start..j]) == name {
            if let Some(end) = find_byte(b, j, b'>') {
                return Some(end + 1);
            }
            return None;
        }
        i = at + 1;
    }
    None
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':')
}

fn ascii_lower(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_ascii_lowercase()
}

fn starts_with_ci(b: &[u8], at: usize, needle: &str) -> bool {
    let n = needle.as_bytes();
    at + n.len() <= b.len() && b[at..at + n.len()].eq_ignore_ascii_case(n)
}

fn find_byte(b: &[u8], from: usize, needle: u8) -> Option<usize> {
    b[from..].iter().position(|x| *x == needle).map(|p| from + p)
}

fn find_bytes(b: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if from >= b.len() || needle.is_empty() {
        return None;
    }
    b[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

/// Decodes the HTML entities a page actually uses, plus numeric references.
///
/// Unknown entities are left verbatim: turning `&notdefined;` into nothing
/// would silently change the text of the page.
pub fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        if semi > 32 {
            out.push('&');
            rest = after;
            continue;
        }
        let entity = &after[..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(ch) => out.push(ch),
            None => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// Reads one document into the shape the collector stores.
///
/// `base` must be the URL the HTML came from: relative links are meaningless
/// without it, and resolving them against a configured host instead would make
/// a page's own navigation point somewhere else.
pub fn extract(html: &str, base: &str) -> PageDocument {
    let mut doc = PageDocument::default();
    let mut in_head = false;
    let mut in_title = false;
    let mut title = String::new();
    let mut heading: Option<(String, String)> = None;
    let mut anchors: Vec<Option<(String, String)>> = Vec::new();
    let mut text = String::new();
    let mut link_map: Vec<Link> = Vec::new();
    let mut seen_links: Vec<String> = Vec::new();
    let mut images: Vec<String> = Vec::new();

    for token in tokenize(html) {
        match token {
            Token::Start { name, attrs, self_closing } => {
                match name.as_str() {
                    "head" => in_head = true,
                    "title" => in_title = true,
                    "h1" | "h2" | "h3" if doc.headings.len() < MAX_HEADINGS => {
                        if heading.is_none() {
                            heading = Some((name.clone(), String::new()));
                        }
                    }
                    "a" => {
                        let href = attr(&attrs, "href").and_then(|h| resolve_url(base, h));
                        anchors.push(href.map(|u| (u.to_string(), String::new())));
                    }
                    "img" if images.len() < MAX_IMAGES => {
                        if let Some(src) = attr(&attrs, "src").and_then(|s| resolve_url(base, s)) {
                            let url = src.to_string();
                            if !images.contains(&url) {
                                images.push(url);
                            }
                        }
                    }
                    "meta" => {
                        let key = attr(&attrs, "name")
                            .or_else(|| attr(&attrs, "property"))
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        if (key == "description" || key == "og:description")
                            && doc.description.is_none()
                        {
                            doc.description = attr(&attrs, "content")
                                .map(normalize_space)
                                .filter(|s| !s.is_empty());
                        }
                    }
                    "link" => {
                        let rel = attr(&attrs, "rel").unwrap_or_default().to_ascii_lowercase();
                        if rel.split_whitespace().any(|r| r == "canonical") && doc.canonical.is_none()
                        {
                            doc.canonical = attr(&attrs, "href")
                                .and_then(|h| resolve_url(base, h))
                                .map(|u| u.to_string());
                        }
                    }
                    "html" => {
                        doc.lang = attr(&attrs, "lang")
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty());
                    }
                    _ => {}
                }
                if self_closing {
                    if in_title && name == "title" {
                        in_title = false;
                        doc.title = Some(normalize_space(&title)).filter(|s| !s.is_empty());
                    }
                    if let Some((tag, captured)) = heading.as_ref() {
                        if tag == &name {
                            let value = normalize_space(captured);
                            if !value.is_empty() && doc.headings.len() < MAX_HEADINGS {
                                doc.headings.push(value);
                            }
                            heading = None;
                        }
                    }
                    if name == "a" {
                        finish_anchor(&mut anchors, &mut link_map, &mut seen_links);
                    }
                }
            }
            Token::End(name) => match name.as_str() {
                "head" => in_head = false,
                "title" => {
                    in_title = false;
                    doc.title = Some(normalize_space(&title)).filter(|s| !s.is_empty());
                }
                "h1" | "h2" | "h3" => {
                    if let Some((tag, captured)) = heading.take() {
                        if tag == name {
                            let value = normalize_space(&captured);
                            if !value.is_empty() && doc.headings.len() < MAX_HEADINGS {
                                doc.headings.push(value);
                            }
                        } else {
                            // A malformed page closed a different heading; the
                            // text still belongs to the body.
                            text.push_str(&captured);
                            text.push(' ');
                        }
                    }
                }
                "a" => finish_anchor(&mut anchors, &mut link_map, &mut seen_links),
                _ => {}
            },
            Token::Text(piece) => {
                // `<title>` lives inside `<head>`, so it must be captured
                // before the head-wide skip: otherwise every title is empty.
                if in_title && title.chars().count() < 1_000 {
                    title.push_str(&piece);
                }
                if !in_head {
                    if text.chars().count() < MAX_TEXT_CHARS {
                        text.push_str(&piece);
                        text.push(' ');
                    }
                    if let Some((_, captured)) = heading.as_mut() {
                        if captured.chars().count() < 1_000 {
                            captured.push_str(&piece);
                            captured.push(' ');
                        }
                    }
                    if let Some(Some((_, captured))) = anchors.last_mut() {
                        if captured.chars().count() < 200 {
                            captured.push_str(&piece);
                            captured.push(' ');
                        }
                    }
                }
            }
        }
    }

    doc.text = normalize_space(&text);
    doc.text = truncate_chars(&doc.text, MAX_TEXT_CHARS);
    doc.links = link_map;
    doc.images = images;
    doc
}

fn finish_anchor(
    anchors: &mut Vec<Option<(String, String)>>,
    links: &mut Vec<Link>,
    seen: &mut Vec<String>,
) {
    let Some(Some((url, captured))) = anchors.pop() else {
        return;
    };
    if links.len() >= MAX_LINKS || seen.contains(&url) {
        return;
    }
    seen.push(url.clone());
    links.push(Link {
        url,
        text: truncate_chars(&normalize_space(&captured), 200),
    });
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.is_empty())
}

fn normalize_space(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n).collect()
    }
}

/// Parses a URL the collector is willing to fetch.
///
/// `reqwest::Url` is the same parser the HTTP client uses, so a string that
/// passes this check cannot be interpreted differently at fetch time. Userinfo
/// is rejected: `https://allowed.example@evil.example/` has an `allowed`
/// hostname to a naive scanner and an `evil.example` destination to the client.
pub fn safe_http_url(raw: &str) -> Option<Url> {
    let mut url = Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if url.host_str().unwrap_or_default().is_empty() || !url.username().is_empty() {
        return None;
    }
    if url.password().is_some() {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}

/// Resolves a (possibly relative) link against the page it was found on.
pub fn resolve_url(base: &str, href: &str) -> Option<Url> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    let base = safe_http_url(base)?;
    let joined = base.join(href).ok()?;
    safe_http_url(joined.as_str())
}

/// `host[:port]` as it should appear in the allow-list.
///
/// The port is included only when it was written explicitly, which is what
/// makes a local test server expressible without weakening the rule for
/// production hosts: `https://example.com:8443/x` is not `example.com`.
pub fn host_key(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    match url.port() {
        Some(port) => format!("{}:{}", host, port),
        None => host,
    }
}

/// Whether a URL's host is on the allow-list.
///
/// A bare host entry requires the scheme's default port. An explicit port in
/// the entry requires that exact port. This is deliberately stricter than
/// comparing host names alone: a collector that followed `https://a.example:8443`
/// after allowing `a.example` would be fetching a different service.
pub fn host_allowed(url: &Url, allowed: &[String]) -> bool {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let port = url.port_or_known_default();
    allowed.iter().any(|entry| {
        let entry = entry.trim().to_ascii_lowercase();
        let (allowed_host, allowed_port) = split_host_port(&entry);
        allowed_host == host
            && match allowed_port {
                Some(p) => port == Some(p),
                None => url.port().is_none(),
            }
    })
}

fn split_host_port(entry: &str) -> (&str, Option<u16>) {
    // IPv6 addresses contain colons of their own, so bracket-aware splitting
    // comes first.
    if let Some(end) = entry.find(']') {
        let host = &entry[..=end];
        let rest = &entry[end + 1..];
        let port = rest.strip_prefix(':').and_then(|p| p.parse().ok());
        return (host, port);
    }
    if let Some((host, port)) = entry.rsplit_once(':') {
        if let Ok(port) = port.parse::<u16>() {
            return (host, Some(port));
        }
    }
    (entry, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tokenizer_reads_tags_attributes_and_text() {
        let tokens = tokenize("<p class='x' data-n=7>Hello <b>world</b></p>");
        assert_eq!(
            tokens[0],
            Token::Start {
                name: "p".into(),
                attrs: vec![("class".into(), "x".into()), ("data-n".into(), "7".into())],
                self_closing: false,
            }
        );
        assert_eq!(tokens[1], Token::Text("Hello ".into()));
        assert_eq!(
            tokens[2],
            Token::Start {
                name: "b".into(),
                attrs: vec![],
                self_closing: false,
            }
        );
        assert_eq!(tokens[3], Token::Text("world".into()));
        assert_eq!(tokens[4], Token::End("b".into()));
        assert_eq!(tokens[5], Token::End("p".into()));
    }

    #[test]
    fn comments_declarations_and_raw_elements_do_not_become_links() {
        let html = "<!-- <a href='https://evil.example'> --> <!DOCTYPE html> \
                    <script>var x = '<a href=\"https://evil.example\">';</script> \
                    <style>a { content: '<a href=\"https://evil.example\">' }</style> \
                    <p>real</p>";
        let doc = extract(html, "https://a.example/page");
        assert!(doc.links.is_empty(), " {:?}", doc.links);
        assert_eq!(doc.text, "real");
    }

    #[test]
    fn entities_are_decoded_once() {
        assert_eq!(decode_entities("a &amp; b &lt;c&gt; &quot;d&quot;"), "a & b <c> \"d\"");
        assert_eq!(decode_entities("&#72;&#x69;"), "Hi");
        assert_eq!(decode_entities("&unknown; & amp;"), "&unknown; & amp;");
    }

    #[test]
    fn the_document_carries_the_fields_the_reader_needs() {
        let html = r#"
            <!doctype html><html lang="ru"><head>
            <title>  Заголовок &amp; тест  </title>
            <meta name="description" content="  Описание  страницы  ">
            <link rel="canonical" href="/news/1">
            </head><body>
            <h1>Первый</h1><h2>Второй</h2>
            <p>  Текст   с пробелами.  </p>
            <a href="/about">О нас</a>
            <a href="https://cdn.example/p.png">Картинка</a>
            <img src="/cover.jpg">
            </body></html>"#;
        let doc = extract(html, "https://a.example/news/1");
        assert_eq!(doc.title.as_deref(), Some("Заголовок & тест"));
        assert_eq!(doc.description.as_deref(), Some("Описание страницы"));
        assert_eq!(doc.lang.as_deref(), Some("ru"));
        assert_eq!(doc.canonical.as_deref(), Some("https://a.example/news/1"));
        assert_eq!(doc.headings, vec!["Первый", "Второй"]);
        assert!(doc.text.contains("Текст с пробелами."));
        // A link label is visible text too, and it is what a reader searches
        // for. Only the `href` is kept separately in `links`.
        assert!(doc.text.contains("О нас"));
        assert_eq!(doc.links[0].url, "https://a.example/about");
        assert_eq!(doc.links[0].text, "О нас");
        assert_eq!(doc.images, vec!["https://a.example/cover.jpg"]);
    }

    #[test]
    fn links_are_deduplicated_by_resolved_url() {
        let doc = extract(
            "<a href='/x'>первая</a><a href='https://a.example/x'>вторая</a>",
            "https://a.example/",
        );
        assert_eq!(doc.links.len(), 1);
        assert_eq!(doc.links[0].text, "первая");
    }

    #[test]
    fn script_looking_like_a_link_is_ignored_but_a_real_link_is_not() {
        let doc = extract(
            "<script>window.href='https://evil.example'</script><a href='/ok'>ok</a>",
            "https://a.example/",
        );
        assert_eq!(doc.links.len(), 1);
        assert_eq!(doc.links[0].url, "https://a.example/ok");
    }

    #[test]
    fn javascript_and_data_links_are_not_resolved() {
        let doc = extract(
            "<a href='javascript:alert(1)'>js</a><a href='data:text/html,x'>data</a>",
            "https://a.example/",
        );
        assert!(doc.links.is_empty());
    }

    #[test]
    fn safe_url_rejects_everything_but_http_and_https() {
        assert!(safe_http_url("https://a.example/x").is_some());
        assert!(safe_http_url("http://a.example:8080/x").is_some());
        assert!(safe_http_url("file:///etc/passwd").is_none());
        assert!(safe_http_url("ftp://a.example/x").is_none());
        assert!(safe_http_url("not a url").is_none());
    }

    #[test]
    fn userinfo_cannot_disguise_the_destination() {
        // Both of these have `a.example` before the `@`; only the second one
        // actually goes there. The URL parser settles the argument.
        assert!(safe_http_url("https://a.example@evil.example/x").is_none());
        assert!(safe_http_url("https://a.example:secret@a.example/x").is_none());
        assert!(safe_http_url("https://a.example/x").is_some());
    }

    #[test]
    fn fragments_are_stripped_so_one_page_has_one_identity() {
        let url = safe_http_url("https://a.example/x#chapter-2").expect("url");
        assert_eq!(url.as_str(), "https://a.example/x");
    }

    #[test]
    fn relative_links_use_the_page_they_came_from() {
        let base = "https://a.example/news/index.html";
        assert_eq!(
            resolve_url(base, "../other").map(|u| u.to_string()),
            Some("https://a.example/other".to_string())
        );
        assert_eq!(
            resolve_url(base, "//cdn.example/x.css").map(|u| u.to_string()),
            Some("https://cdn.example/x.css".to_string())
        );
        assert_eq!(resolve_url("not a url", "/x"), None);
    }

    #[test]
    fn the_allow_list_distinguishes_hosts_and_ports() {
        let allowed = vec!["a.example".to_string(), "127.0.0.1:8080".to_string()];
        assert!(host_allowed(&safe_http_url("https://a.example/x").unwrap(), &allowed));
        assert!(!host_allowed(&safe_http_url("https://a.example:8443/x").unwrap(), &allowed));
        assert!(host_allowed(&safe_http_url("http://127.0.0.1:8080/x").unwrap(), &allowed));
        assert!(!host_allowed(&safe_http_url("http://127.0.0.1:8081/x").unwrap(), &allowed));
        assert!(!host_allowed(&safe_http_url("https://evil.example/x").unwrap(), &allowed));
    }

    #[test]
    fn the_default_port_is_part_of_the_scheme_not_the_entry() {
        let allowed = vec!["a.example".to_string()];
        assert!(host_allowed(&safe_http_url("https://a.example:443/x").unwrap(), &allowed));
        assert!(!host_allowed(&safe_http_url("http://a.example:443/x").unwrap(), &allowed));
    }

    #[test]
    fn an_empty_page_is_a_valid_empty_document() {
        let doc = extract("", "https://a.example/");
        assert_eq!(doc, PageDocument::default());
    }
}
