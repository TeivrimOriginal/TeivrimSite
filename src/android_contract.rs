//! The Android client's wire contract, checked from the Rust side.
//!
//! # Why this module exists
//!
//! The Android app is a second implementation of the same JSON contract, in
//! another language, on a platform that is not available here — so for a long
//! time nothing about it was verified. It was also silently wrong.
//!
//! `Models.kt` names its properties in camelCase, as Kotlin code does, and
//! `kotlinx.serialization` looks for those exact names on the wire unless a
//! naming strategy is configured. The server sends snake_case. With
//! `ignoreUnknownKeys` on and a default on every field, nothing failed: the
//! catalogue answered "found 0", `hasMore` was permanently false so the list
//! never paged past the first screen, and `isAdult` was permanently false,
//! which took the 18+ badge off every adult title. The detail page rendered
//! essentially nothing, because every list and every optional field came back
//! at its default.
//!
//! A browser or a device would have shown that in one run. This checks it
//! instead by comparing the two spellings field by field, so a rename on either
//! side is a failing test rather than a silent default.
//!
//! What it does *not* do is compile the Kotlin. It reads the sources, which is
//! why the parsed sets are asserted against known values first: a parser that
//! quietly found nothing would compare two empty sets and pass.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("не прочитан {}: {}", path.display(), e))
}

/// The serialised field names of every response struct, read out of the sources.
///
/// The only serde attribute that changes a name is `rename`, so that is the
/// only one honoured. `flatten` is resolved by merging the flattened type's own
/// fields in, which is what `ListEntry` needs: the wire carries the summary
/// beside `library`, not under `item`.
fn rust_fields() -> BTreeMap<String, BTreeSet<String>> {
    let mut out = BTreeMap::new();
    let mut flattened: Vec<(String, String)> = Vec::new();
    for file in ["src/models.rs", "src/api/favorites.rs"] {
        collect_fields(&read(file), &mut out, &mut flattened);
    }
    for (outer, inner) in flattened {
        let Some(fields) = out.get(&inner).cloned() else {
            continue;
        };
        if let Some(target) = out.get_mut(&outer) {
            target.extend(fields);
        }
    }
    out
}

/// Every `pub struct NAME { … }` in one file, with the names its fields
/// serialise to, plus every `#[serde(flatten)]` as `(struct, type)`.
fn collect_fields(
    source: &str,
    out: &mut BTreeMap<String, BTreeSet<String>>,
    flattened: &mut Vec<(String, String)>,
) {
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let Some(name) = struct_name(lines[i]) else {
            i += 1;
            continue;
        };
        let mut names = BTreeSet::new();
        let mut rename: Option<String> = None;
        let mut pending_flatten = false;
        i += 1;
        while i < lines.len() {
            let line = lines[i].trim();
            if line.starts_with('}') {
                break;
            }
            if let Some(value) = attr_value(line, "rename") {
                rename = Some(value);
            }
            if line.contains("#[serde(flatten)]") {
                pending_flatten = true;
            }
            if let Some((field, ty)) = pub_field(line) {
                if pending_flatten {
                    pending_flatten = false;
                    flattened.push((name.clone(), ty));
                } else {
                    names.insert(rename.take().unwrap_or(field));
                }
            }
            i += 1;
        }
        out.entry(name.clone()).or_insert_with(|| names.clone());
        // A struct declared twice in one file is not a thing here, and silently
        // taking the first would hide it, so the second has to agree.
        if let Some(existing) = out.get(&name) {
            assert_eq!(existing, &names, "структура {} объявлена дважды по-разному", name);
        }
        i += 1;
    }
}

/// `pub struct Name {`, `pub struct Name<T> {` — not `enum`, not `impl`.
fn struct_name(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix("pub struct ")?;
    let name = rest.split(['<', '{', '(', ':']).next()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// The identifier and type of a `pub field: Type,` line.
fn pub_field(line: &str) -> Option<(String, String)> {
    let rest = line.trim().strip_prefix("pub ")?;
    let (name, tail) = rest.split_once(':')?;
    let name = name.trim();
    if name.is_empty() || !tail.contains(',') {
        return None;
    }
    let plain = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name
            .chars()
            .next()
            .map(|c| c.is_ascii_lowercase() || c == '_')
            .unwrap_or(false);
    plain.then(|| (name.to_string(), tail.trim().trim_end_matches(',').to_string()))
}

/// Every top-level `json!({ … })` object in a file, as a set of keys.
///
/// Five endpoints answer with an ad-hoc object rather than a struct, so their
/// shape lives in a macro call and nowhere else. Matching those shapes by
/// content rather than by hand-written lists is what keeps this from becoming
/// another place to forget to update: add a key to `/api/filters` and no object
/// in the file matches the expected set any more.
fn json_objects(source: &str) -> Vec<BTreeSet<String>> {
    let mut out = Vec::new();
    let mut search_from = 0usize;
    while let Some(at) = source[search_from..].find("json!(") {
        let open = search_from + at + "json!(".len();
        let Some(start) = source[open..].find('{').map(|i| open + i) else {
            break;
        };
        // A stack rather than a depth counter, because the error envelope nests
        // one object inside another and both are a response shape a client has a
        // data class for.
        let mut stack: Vec<BTreeSet<String>> = Vec::new();
        let mut token = String::new();
        let mut in_string = false;
        let mut end = source.len();
        for (at, c) in source[start..].char_indices() {
            if in_string {
                if c == '\\' {
                    continue;
                }
                if c == '"' {
                    in_string = false;
                    // A key is a string that is immediately followed by `:`.
                    if source[start + at + 1..].starts_with(':') {
                        if let Some(current) = stack.last_mut() {
                            current.insert(std::mem::take(&mut token));
                        }
                    }
                    token.clear();
                } else {
                    token.push(c);
                }
                continue;
            }
            match c {
                '"' => in_string = true,
                '{' => stack.push(BTreeSet::new()),
                '[' => {
                    // An array carries no keys, but it still has to be tracked so
                    // a `}` inside it does not close the object.
                    stack.push(BTreeSet::new());
                }
                '}' | ']' => {
                    let Some(finished) = stack.pop() else { break };
                    if !finished.is_empty() {
                        out.push(finished);
                    }
                    if stack.is_empty() {
                        end = start + at;
                        break;
                    }
                }
                _ => {}
            }
        }
        search_from = end.max(open);
    }
    out
}

// -------------------------------------------------------------- the Kotlin

/// Every `@Serializable data class` in the Android sources, with the wire name
/// of each of its properties.
///
/// A property is named in camelCase in Kotlin and arrives as snake_case, so the
/// conversion is the same one `JsonNamingStrategy.SnakeCase` performs. That
/// equivalence is not assumed: [`the_naming_strategy_is_actually_configured`]
/// fails if the strategy is ever removed, and the snake_case this function
/// computes then stops describing anything real.
fn kotlin_classes() -> BTreeMap<String, BTreeSet<String>> {
    let mut out = BTreeMap::new();
    for file in [
        "android/app/src/main/java/ru/teivrim/anime/data/Models.kt",
        "android/app/src/main/java/ru/teivrim/anime/data/AnimeRepository.kt",
    ] {
        collect_kotlin(&read(file), &mut out);
    }
    out
}

/// The string value of `#[serde(rename = "…")]` or `@SerialName("…")`.
fn attr_value(line: &str, key: &str) -> Option<String> {
    if key == "SerialName" {
        let open = "@SerialName(\"";
        let at = line.find(open)?;
        let rest = &line[at + open.len()..];
        let end = rest.find('"')?;
        return Some(rest[..end].to_string());
    }
    let open = format!("{} = \"", key);
    let at = line.find(&open)?;
    let rest = &line[at + open.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn collect_kotlin(source: &str, out: &mut BTreeMap<String, BTreeSet<String>>) {
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let Some(name) = kotlin_class_name(lines[i]) else {
            i += 1;
            continue;
        };
        let mut names = BTreeSet::new();
        if closes_here(lines[i]) {
            // A one-line class: `data class X(val a: T = 0, val b: T = 0)`.
            // Reading only the following lines here would swallow whatever comes
            // next, which is how two classes end up merged into one entry.
            collect_kotlin_properties(lines[i], &mut names);
        } else {
            i += 1;
            while i < lines.len() {
                let line = lines[i].trim();
                if line.starts_with(')') {
                    break;
                }
                collect_kotlin_properties(line, &mut names);
                i += 1;
            }
        }
        out.entry(name.clone()).or_insert_with(|| names.clone());
        if let Some(existing) = out.get(&name) {
            assert_eq!(existing, &names, "класс {} объявлен дважды по-разному", name);
        }
        i += 1;
    }
}

/// Whether a declaration line already holds the whole parameter list.
fn closes_here(line: &str) -> bool {
    match (line.find('('), line.rfind(')')) {
        (Some(open), Some(close)) => close > open,
        _ => false,
    }
}

/// Adds every `val` in a fragment of source, splitting on commas so a one-line
/// class and a multi-line one go through the same code.
///
/// Only a class declaration has its parameters wrapped in parentheses. A field
/// line has parentheses in its *default value* — `val genres: List<Genre> =
/// emptyList()` — and taking the text between the first `(` and the last `)`
/// there throws the field name away and returns the default instead, which is
/// how four `List<String>` fields and every `List<Genre>` quietly went missing.
fn collect_kotlin_properties(fragment: &str, out: &mut BTreeSet<String>) {
    let body = if fragment.contains("class ") {
        match fragment.find('(') {
            Some(open) => {
                let rest = &fragment[open + 1..];
                match rest.rfind(')') {
                    Some(close) => &rest[..close],
                    None => rest,
                }
            }
            None => fragment,
        }
    } else {
        fragment
    };
    let mut depth = 0i32;
    let mut start = 0usize;
    for (at, c) in body.char_indices() {
        match c {
            '(' | '[' | '<' => depth += 1,
            ')' | ']' | '>' => depth -= 1,
            ',' if depth == 0 => {
                if let Some(prop) = kotlin_property(body[start..at].trim()) {
                    out.insert(prop);
                }
                start = at + 1;
            }
            _ => {}
        }
    }
    if let Some(prop) = kotlin_property(body[start..].trim()) {
        out.insert(prop);
    }
}

/// `data class Name(` or `data class Name<T>(`, with or without a leading
/// `private` and with `@Serializable` above it.
fn kotlin_class_name(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix("data class ")?;
    let name = rest.split(['<', '(', ':', ' ']).next()?.trim();
    let opens = rest.contains('(');
    (!name.is_empty() && opens).then(|| name.to_string())
}

/// The wire name of one `val` declaration, honouring an inline `@SerialName`.
fn kotlin_property(line: &str) -> Option<String> {
    if !(line.starts_with("val ") || line.starts_with("override val ")) {
        return None;
    }
    let explicit = attr_value(line, "SerialName");
    if let Some(name) = explicit {
        return Some(name);
    }
    let rest = line
        .trim()
        .trim_start_matches("override")
        .trim_start()
        .strip_prefix("val ")?;
    let name = rest.split(':').next()?.trim();
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some(to_snake_case(name))
}

/// `titleRomaji` → `title_romaji`, `uid` → `uid`.
///
/// The rule kotlinx.serialization uses: a lower-case letter followed by an
/// upper-case one is a word boundary. Digits stay attached to the word they
/// follow, so `perPage2` becomes `per_page2` and not `per_page_2` — there is no
/// such field, and guessing differently from the library would make this whole
/// comparison a lie.
fn to_snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut previous: Option<char> = None;
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            let boundary = i > 0
                && previous.map(|p| p.is_ascii_lowercase() || p.is_ascii_digit()).unwrap_or(false);
            if boundary {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
        previous = Some(c);
    }
    out
}

/// The response shapes that are written as a `json!` literal rather than a
/// struct, and the one whose Kotlin name differs from the server's.
///
/// Five endpoints answer with an ad-hoc object: `/api/filters`, `/api/genres`,
/// `/api/favorites/counts`, the error envelope and its detail. The Android
/// client has a data class for each, so leaving them out would compare twenty
/// types and quietly skip the five that are easiest to get wrong. `Counts` is
/// named `FavoritesCounts` on the client, which is the one renaming in the list.
const AD_HOC: &[(&str, Option<&str>, &str, &[&str])] = &[
    (
        "Filters",
        None,
        "src/api/handlers.rs",
        &["formats", "statuses", "seasons", "countries", "year_min", "year_max"],
    ),
    ("GenresResponse", None, "src/api/handlers.rs", &["genres"]),
    (
        "FavoritesCounts",
        Some("Counts"),
        "src/api/favorites.rs",
        &["watching", "planned", "completed", "dropped", "paused", "favorites", "total"],
    ),
    ("ApiErrorBody", None, "src/error.rs", &["error"]),
    ("ApiErrorDetail", None, "src/error.rs", &["code", "message"]),
];

/// The same names, read back from the server source, so the table above cannot
/// drift: it is checked against the real struct or the real `json!` literal.
fn ad_hoc_shapes() -> BTreeMap<String, BTreeSet<String>> {
    let mut cache: BTreeMap<String, Vec<BTreeSet<String>>> = BTreeMap::new();
    let structs = rust_fields();
    let mut out = BTreeMap::new();
    for (name, server_struct, file, expected) in AD_HOC {
        let want: BTreeSet<String> = expected.iter().map(|s| s.to_string()).collect();
        if let Some(server_struct) = server_struct {
            let found = structs
                .get(*server_struct)
                .unwrap_or_else(|| panic!("в {} нет структуры {}", file, server_struct));
            assert_eq!(found, &want, "{} в {} разошёлся с таблицей", name, file);
        } else {
            let source = read(file);
            let objects = cache
                .entry(file.to_string())
                .or_insert_with(|| json_objects(&source));
            assert!(
                objects.contains(&want),
                "в {} нет объекта json! с ключами {:?}; найдено: {:?}",
                file,
                want,
                objects
            );
        }
        out.insert((*name).to_string(), want);
    }
    out
}

/// The query parameter names `CatalogFilter.toQuery` puts on the wire.
///
/// `None` when the function is not found, because a parser that finds nothing
/// and a parser looking in the wrong place look identical from here. Returning
/// `Option` also keeps the `.expect` in the test module, where
/// `src/guard.rs` allows it and this one would not.
fn android_filter_keys(models: &str) -> Option<BTreeSet<String>> {
    let body = models
        .split("fun toQuery()")
        .nth(1)?
        .split("fun activeCount")
        .next()?;
    let mut keys = BTreeSet::new();
    for line in body.lines() {
        // `if (q.isNotBlank()) put("q", q)` — the call is at the end of the
        // line, not the start of it.
        let Some(at) = line.find("put(\"") else { continue };
        let rest = &line[at + "put(\"".len()..];
        let Some(end) = rest.find('"') else { continue };
        keys.insert(rest[..end].to_string());
    }
    Some(keys)
}

/// The pairs this module knows how to compare.
///
/// A type missing from this table is a gap in the check rather than a pass, so
/// [`every_serializable_android_class_is_compared`] fails when one is added.
const PAIRS: &[(&str, &str)] = &[
    ("Paged", "Paged"),
    ("Genre", "Genre"),
    ("AnimeSummary", "AnimeSummary"),
    ("SourceIds", "SourceIds"),
    ("NamedRef", "NamedRef"),
    ("Relation", "Relation"),
    ("ExternalLink", "ExternalLink"),
    ("StreamingLink", "StreamingLink"),
    ("Recommendation", "Recommendation"),
    ("Tag", "Tag"),
    ("Person", "Person"),
    ("Trailer", "Trailer"),
    ("LibraryEntry", "LibraryEntry"),
    ("AnimeDetail", "AnimeDetail"),
    ("ListEntry", "ListEntry"),
    ("Suggestion", "Suggestion"),
    ("AuthResponse", "AuthResponse"),
    ("PublicUser", "PublicUser"),
    ("Filters", "Filters"),
    ("GenresResponse", "GenresResponse"),
    ("FavoritesCounts", "FavoritesCounts"),
    ("ApiErrorBody", "ApiErrorBody"),
    ("ApiErrorDetail", "ApiErrorDetail"),
];

/// Types with no counterpart in the server sources, with the reason.
const HAND_WRITTEN: &[&str] = &[
    // `genre_anime` answers with a `Paged<AnimeSummary>`; there is no struct of
    // its own on either side.
    "CatalogFilter",
    "RegisterPayload",
    "LoginPayload",
    "UpsertPayload",
    "CardData",
];

#[cfg(test)]
mod tests {
    use super::*;

    // -------------------------------------------------- the parsers are real

    #[test]
    fn the_rust_side_is_read_and_the_parsers_match_the_source() {
        let fields = rust_fields();
        assert!(fields.len() > 15, "разобрано {} структур", fields.len());
        // Spot checks on three different shapes: a plain struct, one with a
        // `rename`, and one with a `flatten`.
        let summary = fields.get("AnimeSummary").expect("AnimeSummary");
        assert!(summary.contains("title_romaji") && summary.contains("is_adult"), "{:?}", summary);
        let link = fields.get("ExternalLink").expect("ExternalLink");
        assert!(link.contains("type"), "rename не прочитан: {:?}", link);
        assert!(!link.contains("kind"), "имя поля не переименовано: {:?}", link);
        let entry = fields.get("ListEntry").expect("ListEntry");
        assert!(entry.contains("cover"), "flatten не развёрнут: {:?}", entry);
        assert!(entry.contains("library"), "{:?}", entry);
        let paged = fields.get("Paged").expect("Paged");
        for key in ["items", "per_page", "total_pages", "has_more"] {
            assert!(paged.contains(key), "в Paged нет {}: {:?}", key, paged);
        }
    }

    #[test]
    fn the_kotlin_side_is_read_and_the_parsers_match_the_source() {
        let classes = kotlin_classes();
        assert!(classes.len() > 15, "разобрано {} классов", classes.len());
        let summary = classes.get("AnimeSummary").expect("AnimeSummary");
        // camelCase in the source, snake_case on the wire.
        assert!(summary.contains("title_romaji"), "{:?}", summary);
        assert!(!summary.contains("titleRomaji"), "имя не переведено: {:?}", summary);
        // A field whose default is a call — `List<Genre> = emptyList()` — is the
        // one the parser used to lose, so it is named here rather than left for
        // the comparison test to notice.
        assert!(summary.contains("genres"), "поле с вызовом в значении по умолчанию потеряно: {:?}", summary);
        // And a generic parameter list, for the same reason.
        let paged = classes.get("Paged").expect("Paged");
        assert!(paged.contains("items"), "поле сразу за параметрами типа потеряно: {:?}", paged);
        assert!(paged.contains("has_more") && paged.contains("total_pages"), "{:?}", paged);
        // An explicit `@SerialName` wins over the conversion, which is what
        // makes `ExternalLink.type` work even though `type` is a Kotlin keyword.
        assert!(classes.get("ExternalLink").unwrap().contains("type"));
        let counts = classes.get("FavoritesCounts").expect("FavoritesCounts");
        assert!(counts.contains("favorites") && counts.contains("total"), "{:?}", counts);
        // A one-line class is parsed as itself and does not swallow the next one.
        assert_eq!(classes.get("GenresResponse").unwrap(), &["genres".into()].into());
        assert!(classes.contains_key("ApiErrorDetail"), "однострочный класс съел следующий");
    }

    #[test]
    fn snake_case_conversion_matches_what_kotlinx_serialization_does() {
        for (camel, snake) in [
            ("uid", "uid"),
            ("title", "title"),
            ("titleRomaji", "title_romaji"),
            ("coverColor", "cover_color"),
            ("isAdult", "is_adult"),
            ("isFavorite", "is_favorite"),
            ("hasMore", "has_more"),
            ("totalPages", "total_pages"),
            ("perPage", "per_page"),
            ("ageRating", "age_rating"),
            ("externalLinks", "external_links"),
            ("nameRu", "name_ru"),
            ("isMain", "is_main"),
            ("isLicensed", "is_licensed"),
            ("meanScore", "mean_score"),
            ("ratingCount", "rating_count"),
            ("coverSmall", "cover_small"),
            ("descriptionRu", "description_ru"),
            ("startDate", "start_date"),
            ("seasonYear", "season_year"),
            ("updatedAt", "updated_at"),
            ("yearMin", "year_min"),
            ("expiresAt", "expires_at"),
            ("createdAt", "created_at"),
            // An acronym is one word: the boundary rule needs a lower-case
            // letter or a digit in front of the capital, and `ID` has neither.
            ("ID", "id"),
            ("aB", "a_b"),
            ("already_snake", "already_snake"),
        ] {
            assert_eq!(to_snake_case(camel), snake, "{} -> {}", camel, snake);
        }
    }

    /// The conversion above is only what the library does while the strategy is
    /// configured. This is the test that would have caught the original bug: a
    /// build with the strategy removed still compiles, still installs, and
    /// silently reads defaults.
    #[test]
    fn the_naming_strategy_is_actually_configured() {
        let client = read("android/app/src/main/java/ru/teivrim/anime/data/ApiClient.kt");
        assert!(
            client.contains("import kotlinx.serialization.json.JsonNamingStrategy"),
            "JsonNamingStrategy не импортирован"
        );
        // Both halves of the client need it: the decoding one is what was
        // broken, the encoding one is what keeps a request body honest.
        let configured = client.matches("namingStrategy = JsonNamingStrategy.SnakeCase").count();
        assert_eq!(configured, 2, "стратегия настроена {} раз, а не на обоих Json", configured);
        assert!(client.contains("ignoreUnknownKeys = true"), "настройка декодера изменилась");
    }

    // ------------------------------------------------ the contract itself

    /// The check itself, over every known pair.
    ///
    /// Run in both directions because both failures are silent. A field the
    /// client reads and the server never sends becomes its default — a lost
    /// `is_adult`, a permanently false `has_more`. A field the server sends and
    /// the client ignores becomes missing content: the detail page's tags,
    /// staff, recommendations and external links all live in exactly those
    /// fields.
    #[test]
    fn the_android_client_and_the_server_agree_on_every_field() {
        let mut rust = rust_fields();
        for (name, shape) in ad_hoc_shapes() {
            assert!(
                rust.insert(name.clone(), shape).is_none(),
                "{} описан и структурой, и json! — одно из двух устареет",
                name
            );
        }
        let kotlin = kotlin_classes();
        let mut problems: Vec<String> = Vec::new();

        for (rust_name, kotlin_name) in PAIRS {
            let Some(server) = rust.get(*rust_name) else {
                problems.push(format!("в Rust нет структуры {}", rust_name));
                continue;
            };
            let Some(client) = kotlin.get(*kotlin_name) else {
                problems.push(format!("в Android нет класса {}", kotlin_name));
                continue;
            };
            let phantom: Vec<&String> = client.difference(server).collect();
            let unseen: Vec<&String> = server.difference(client).collect();
            if !phantom.is_empty() {
                problems.push(format!(
                    "{}: клиент читает то, чего сервер не шлёт — будет значение по умолчанию: {:?}",
                    kotlin_name, phantom
                ));
            }
            if !unseen.is_empty() {
                problems.push(format!(
                    "{}: сервер шлёт то, чего клиент не знает — контент пропадёт: {:?}",
                    kotlin_name, unseen
                ));
            }
        }
        assert!(problems.is_empty(), "рассогласование Android и API:\n{}", problems.join("\n"));
    }

    /// A new `@Serializable data class` that nobody added to [`PAIRS`] would
    /// otherwise be compared by nothing at all, which is the failure mode this
    /// module was written to end.
    #[test]
    fn every_serializable_android_class_is_compared() {
        let kotlin = kotlin_classes();
        let known: BTreeSet<&str> = PAIRS
            .iter()
            .map(|(_, k)| *k)
            .chain(HAND_WRITTEN.iter().copied())
            .collect();
        let orphans: Vec<&String> = kotlin.keys().filter(|k| !known.contains(k.as_str())).collect();
        assert!(
            orphans.is_empty(),
            "класс(ы) не в таблице PAIRS и не в HAND_WRITTEN: {:?}",
            orphans
        );
        // And the other direction: a table entry whose class has been renamed
        // away, which would otherwise read as "not compared" and pass.
        let stale: Vec<&str> = PAIRS
            .iter()
            .map(|(_, k)| *k)
            .filter(|k| !kotlin.contains_key(*k))
            .collect();
        assert!(stale.is_empty(), "в таблице есть несуществующие классы: {:?}", stale);
    }

    /// The query parameters the Android catalogue screen sends are the same
    /// names the list endpoint parses, and the two catalogues are maintained
    /// separately, so this is the same drift the web frontend had.
    #[test]
    fn the_android_filter_keys_are_parameters_the_api_accepts() {
        let sent = android_filter_keys(&read(
            "android/app/src/main/java/ru/teivrim/anime/data/Models.kt",
        ))
        .expect("CatalogFilter.toQuery в Models.kt");
        assert!(sent.len() > 10, "разобрано {:?} параметров", sent);

        let server = read("src/models.rs");
        let query = server
            .split("pub struct ListQuery {")
            .nth(1)
            .and_then(|s| s.split('}').next())
            .expect("ListQuery ?? models.rs");
        let mut accepted: BTreeSet<String> = query
            .lines()
            .filter_map(|l| l.split("pub ").nth(1)?.split(':').next())
            .map(|k| k.trim().to_string())
            .collect();
        // The alias the client may legitimately use for a bookmarked link.
        let aliases: BTreeSet<String> = query
            .lines()
            .filter_map(|l| l.trim().strip_prefix("#[serde(alias = \"")?.split('"').next().map(str::to_string))
            .collect();
        for alias in &aliases {
            accepted.insert(alias.clone());
        }
        assert!(accepted.contains("has_russian"), "список параметров не разобран: {:?}", accepted);

        let unknown: Vec<&String> = sent.iter().filter(|k| !accepted.contains(*k)).collect();
        assert!(
            unknown.is_empty(),
            "Android шлёт параметр, которого нет в ListQuery (даст 400 на весь каталог): {:?}",
            unknown
        );
    }

    /// The filter state has to be removable by the key it is sent under, or a
    /// chip on the Android screen clears nothing and looks broken.
    #[test]
    fn every_filter_the_android_screen_sends_it_can_also_clear() {
        let sent = android_filter_keys(&read(
            "android/app/src/main/java/ru/teivrim/anime/data/Models.kt",
        ))
        .expect("CatalogFilter.toQuery в Models.kt");

        let models = read("android/app/src/main/java/ru/teivrim/anime/data/Models.kt");
        let without = models
            .split("fun without(key: String)")
            .nth(1)
            .and_then(|s| s.split("else -> this").next())
            .expect("CatalogFilter.without");
        let cleared: BTreeSet<String> = without
            .lines()
            .filter_map(|l| l.trim().strip_prefix('"')?.split('"').next().map(str::to_string))
            .collect();

        // Two keys stand for a pair of fields on purpose — the year and score
        // ranges are one chip each — so they are named by their group.
        let grouped = |k: &str| k.starts_with("year") || k.starts_with("score");
        let missing: Vec<&String> = sent
            .iter()
            .filter(|k| !cleared.contains(*k))
            .filter(|k| !grouped(k))
            .collect();
        assert!(missing.is_empty(), "фильтр отправляется, но не снимается: {:?}", missing);

        // And the groups themselves have to be removable, or a chip that clears
        // half a range is worse than none.
        for group in ["year", "score"] {
            assert!(cleared.contains(group), "диапазон {} нельзя снять", group);
        }
    }
}

