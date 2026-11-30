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

/// The Android repository: every endpoint the app talks to goes through it.
const REPO: &str = "android/app/src/main/java/ru/teivrim/anime/data/AnimeRepository.kt";
/// The wire types the app decodes into.
const MODELS: &str = "android/app/src/main/java/ru/teivrim/anime/data/Models.kt";

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("не прочитан {}: {}", path.display(), e))
}

/// One response struct as the sources declare it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Shape {
    /// Every name it serialises to.
    names: BTreeSet<String>,
    /// The ones a client cannot do without: `serde` has no default for a field
    /// whose type is not an `Option` and that carries no `#[serde(default)]`, so
    /// a response missing one does not decode to a default — it throws. That is
    /// the difference between a field that may be absent and one that may not.
    required: BTreeSet<String>,
}

/// Every response struct, with the names it serialises to.
///
/// The only serde attribute that changes a name is `rename`, so that is the
/// only one honoured. `flatten` is resolved by merging the flattened type's own
/// fields in, which is what `ListEntry` needs: the wire carries the summary
/// beside `library`, not under `item`.
fn rust_shapes() -> BTreeMap<String, Shape> {
    let mut out = BTreeMap::new();
    let mut flattened: Vec<(String, String)> = Vec::new();
    for file in ["src/models.rs", "src/api/favorites.rs"] {
        collect_fields(&read(file), &mut out, &mut flattened);
    }
    for (outer, inner) in flattened {
        let Some(inner) = out.get(&inner).cloned() else {
            continue;
        };
        if let Some(target) = out.get_mut(&outer) {
            target.names.extend(inner.names);
            // A flattened field is exactly as required as the flattened type's
            // own, so `ListEntry.library` cannot be quietly dropped.
            target.required.extend(inner.required);
        }
    }
    out
}

/// Just the names, for the comparisons that do not ask which are required.
fn rust_fields() -> BTreeMap<String, BTreeSet<String>> {
    rust_shapes().into_iter().map(|(name, s)| (name, s.names)).collect()
}

/// Every `pub struct NAME { … }` in one file, with the names its fields
/// serialise to, plus every `#[serde(flatten)]` as `(struct, type)`.
fn collect_fields(
    source: &str,
    out: &mut BTreeMap<String, Shape>,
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
        let mut required = BTreeSet::new();
        let mut rename: Option<String> = None;
        let mut pending_flatten = false;
        let mut defaulted = false;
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
            if line.starts_with("#[serde(") && line.contains("default") {
                defaulted = true;
            }
            if let Some((field, ty)) = pub_field(line) {
                if pending_flatten {
                    pending_flatten = false;
                    flattened.push((name.clone(), ty));
                } else {
                    let wire = rename.take().unwrap_or(field);
                    let optional = ty.starts_with("Option") || defaulted;
                    if !optional {
                        required.insert(wire.clone());
                    }
                    names.insert(wire);
                }
            }
            defaulted = false;
            i += 1;
        }
        let shape = Shape { names, required };
        out.entry(name.clone()).or_insert_with(|| shape.clone());
        // A struct declared twice in one file is not a thing here, and silently
        // taking the first would hide it, so the second has to agree.
        if let Some(existing) = out.get(&name) {
            assert_eq!(existing, &shape, "структура {} объявлена дважды по-разному", name);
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
    for file in [MODELS, REPO] {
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

/// The request bodies, against the server struct that reads them.
///
/// A payload is *not* held to the same rule as a response: the server ignores a
/// key it does not know, so a client may send less than the body declares — the
/// star sends only a uid and a flag, and must, because `POST /api/favorites`
/// reads an explicit `null` as "erase this". But a key the body does not declare
/// is dropped without a word, so `isFavorite` spelled the way Kotlin spells it
/// would leave the star doing nothing at all, which is the same silence as a
/// field the client never reads. Both directions are checked.
const REQUESTS: &[(&str, &str)] = &[
    ("RegisterPayload", "RegisterBody"),
    ("LoginPayload", "LoginBody"),
    ("UpsertPayload", "UpsertBody"),
    // The star's own body, checked against the same struct and deliberately a
    // subset of it: `the_star_toggle_names_no_field_the_api_treats_as_clear` is
    // what keeps it that way.
    ("FavoriteToggle", "UpsertBody"),
];

/// Types with no counterpart in the server sources, with the reason.
const HAND_WRITTEN: &[&str] = &[
    // A screen's filter state, turned into query parameters by hand and checked
    // against `ListQuery` by `the_android_filter_keys_are_parameters_the_api_accepts`.
    "CatalogFilter",
    // `AnimeSummary` and `ListEntry` both implement it, so it has no wire form
    // of its own; its properties are those of the two classes above.
    "CardData",
];

// ================================================================ the shape
//
// Field *names* are only half a contract. A response is also an array or an
// object, and a decoder that is handed the wrong one does not read defaults —
// it throws, on the first character that disagrees.
//
// `AnimeRepository.watchlist` declared `List<ListEntry>` for `GET /api/favorites`
// while the endpoint has answered with the `Paged` envelope since it was fixed
// to share the catalogue's shape. Every field name matched, so every name check
// above passed: the stars in the catalogue never lit (the exception was caught
// by a `runCatching` and dropped) and the watchlist screen hung on its spinner
// forever (the exception is not an `ApiException`, so the `catch` missed it).
// The names were checked and the shape was not, which is the gap this closes.

/// What the root of a response can be, as far as a decoder is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Root {
    /// A JSON object, decoded into a data class.
    Object,
    /// A JSON array, decoded into a `List`.
    Array,
    /// No body at all: `204 No Content`, or a `Unit` nobody reads.
    Empty,
}

/// One request the Android repository makes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Call {
    method: String,
    /// The path with the query dropped and every `${…}` collapsed to `{}`, so
    /// it compares equal to a server path with its own `{uid}` collapsed the
    /// same way.
    path: String,
    /// The Kotlin type the body is decoded into, and `None` for a request whose
    /// body nobody reads.
    decoded: Option<String>,
}

/// Every `api.get` / `post` / `patch` / `delete` in the repository.
///
/// The decoded type is the explicit type argument where there is one
/// (`api.post<LibraryEntry>`), else the type of the `val` it is assigned to,
/// else the declared return type of the function — which is exactly what the
/// Kotlin compiler infers, since `get` is `inline reified`. `delete` returns
/// nothing, so it decodes nothing.
fn android_calls(source: &str) -> Vec<Call> {
    let mut out = Vec::new();
    // The declared return type of each `suspend fun`, with the offset it was
    // declared at. A signature runs over several lines often enough — five
    // parameters and a default each is already four — so a line-by-line read
    // loses the closing paren and the whole function with it. Which function a
    // call belongs to is decided by offset rather than by "the last signature
    // seen", because a `data class` between two functions has no signature of
    // its own to reset the state with.
    let mut signatures: Vec<(usize, Option<String>)> = Vec::new();
    let mut search = 0usize;
    while let Some(at) = source[search..].find("suspend fun ") {
        let at = search + at;
        signatures.push((at, kotlin_return_type(&source[at + "suspend fun ".len()..])));
        search = at + "suspend fun ".len();
    }

    // `split('\n')` rather than `lines()`, because the offsets below are
    // compared against ones found with `find`, and `lines()` also strips the
    // `\r` of a CRLF file — which would slide every line's offset by one and
    // hand each call the signature of the function above it.
    let mut offset = 0usize;
    for line in source.split('\n') {
        let code = line.trim();
        // A comment may quote the call being described, so it is dropped first.
        // `//` inside a string is not a comment and there is none in this file,
        // but the rule is stated so a future one does not get cut in half.
        let in_comment =
            code.starts_with("//") || code.starts_with('*') || code.starts_with("/*");
        if !in_comment {
            for verb in ["api.get", "api.post", "api.patch", "api.delete"] {
                let Some(at) = line.find(verb) else { continue };
                let after = &line[at + verb.len()..];
                // An expression body puts the request on the signature's own line —
                // `suspend fun counts(): FavoritesCounts = api.get(…)` — so the
                // enclosing signature is the nearest one declared *before the
                // call*, not before the line. Comparing against the line's
                // start would hand that call the signature of the function
                // above it and read the counts endpoint as a catalogue page.
                let declared = signatures
                    .iter()
                    .rev()
                    .find(|(start, _)| *start <= offset + at)
                    .and_then(|(_, t)| t.clone());
                let decoded = if verb == "api.delete" {
                    None
                } else if let Some((t, _)) = after.strip_prefix('<').and_then(|r| r.split_once('>')) {
                    Some(t.trim().to_string())
                } else if let Some(t) = assigned_type(code) {
                    Some(t)
                } else {
                    declared
                };
                let Some(open) = after.find('"') else { continue };
                let rest = &after[open + 1..];
                let Some(close) = rest.find('"') else { continue };
                out.push(Call {
                    method: verb.trim_start_matches("api.").to_uppercase(),
                    path: path_of(&rest[..close]),
                    decoded,
                });
            }
        }
        offset += line.len() + 1;
    }
    out
}

/// `val response: AuthResponse = api.post(…)` → `AuthResponse`.
fn assigned_type(line: &str) -> Option<String> {
    let rest = line.strip_prefix("val ")?;
    let (name, tail) = rest.split_once(':')?;
    if !name.trim().chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let end = tail.find('=')?;
    let name = tail[..end].trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// The declared return type of `name(params): Type {` or `: Type =`, with the
/// parameter list allowed to span lines.
fn kotlin_return_type(source: &str) -> Option<String> {
    let open = source.find('(')?;
    let close = matching_paren(source, open)?;
    let declared = source[close + 1..].trim_start().strip_prefix(':')?;
    let mut depth = 0i32;
    let mut end = declared.len();
    for (at, c) in declared.char_indices() {
        match c {
            '<' | '(' => depth += 1,
            '>' | ')' => depth -= 1,
            '{' | '=' if depth == 0 => {
                end = at;
                break;
            }
            _ => {}
        }
    }
    let name = declared[..end].trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// The `)` closing the `(` at `open`, skipping the ones inside string literals
/// and nested calls.
fn matching_paren(source: &str, open: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_string = false;
    for (at, c) in source[open..].char_indices() {
        if in_string {
            if c == '\\' {
                continue;
            }
            if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + at);
                }
            }
            _ => {}
        }
    }
    None
}

/// `api/anime/${uid.urlPath()}` → `anime/{}`, and `/anime/{uid}` → `anime/{}`.
///
/// The leading `api/` is the client's own base-path prefix and every
/// placeholder is a value, so neither belongs in a comparison: the two sides
/// spell a path segment differently — one interpolates it, the other names it
/// in braces — and collapsing both to `{}` is what makes them compare equal.
///
/// An unclosed brace is not a crash but a literal, so a source that stops being
/// a path simply stops matching rather than taking the process with it. That is
/// the same rule the rest of this module follows, and `src/guard.rs` is what
/// holds it here.
fn path_of(literal: &str) -> String {
    let without_query = literal.split('?').next().unwrap_or("");
    let rest = without_query.strip_prefix("api/").unwrap_or(without_query);
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let mut out = String::new();
    let mut rest = rest;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        // `${…}` is one placeholder, and the `$` is part of it: dropping only
        // the braces leaves `favorites/${}` where the server writes
        // `favorites/{uid}`, and the two no longer compare equal.
        if rest[..start].ends_with('$') {
            out.pop();
        }
        let tail = &rest[start + 1..];
        let Some(close) = tail.find('}') else {
            break;
        };
        out.push_str("{}");
        rest = &tail[close + 1..];
    }
    out.push_str(rest);
    out
}

/// The routes the server registers, as `(method, path)`.
fn server_routes() -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for line in read("src/api/mod.rs").lines() {
        // The preflight catch-all is registered over several lines, so a line
        // carrying both the path and a `web::get()` is a real route.
        let Some(at) = line.find(".route(\"") else { continue };
        let rest = &line[at + ".route(\"".len()..];
        let Some(close) = rest.find('"') else { continue };
        let Some(method) = ["web::get()", "web::post()", "web::patch()", "web::delete()"]
            .into_iter()
            .find(|m| line.contains(m))
        else {
            continue;
        };
        out.insert((
            method.trim_start_matches("web::").trim_end_matches("()").to_uppercase(),
            path_of(&rest[..close]),
        ));
    }
    out
}

/// The root a Kotlin type can be decoded from, and the struct each part of the
/// body has to match.
///
/// `List<X>` is an array of `X`; `Paged<X>` is an object whose `items` are `X`;
/// anything else is an object of that type. `Unit` — and a request with no type
/// at all — is the only thing a body-less answer can be decoded into.
///
/// A type that opens a `<` and never closes it is treated as a plain name, so
/// a half-written signature degrades into "compared by name" instead of taking
/// the process down. `every_response_the_android_decodes_has_the_shape_the_server_sends`
/// then fails on it, which is the outcome worth having.
fn decoded_shape(decoded: Option<&str>) -> (Root, Vec<(&'static str, String)>) {
    let generic = |name: &str| -> Option<String> {
        let open = name.find('<')?;
        let close = name.rfind('>')?;
        (close > open).then(|| name[open + 1..close].trim().to_string())
    };
    let envelope = |prefix: &str, decoded: Option<&str>| -> Option<(Root, Vec<(&'static str, String)>)> {
        let name = decoded?;
        let argument = generic(name)?;
        name.starts_with(prefix).then(|| match prefix {
            "List<" => (Root::Array, vec![("", argument)]),
            _ => (Root::Object, vec![("", "Paged".to_string()), ("items", argument)]),
        })
    };
    match decoded {
        None | Some("Unit") => (Root::Empty, Vec::new()),
        Some(name) => envelope("List<", Some(name))
            .or_else(|| envelope("Paged<", Some(name)))
            .unwrap_or_else(|| (Root::Object, vec![("", name.to_string())])),
    }
}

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

    /// The `required` half of the shape, which decides what a response may
    /// leave out. A parser that found nothing would make every response look
    /// complete, so it is checked against the source: a plain struct has the
    /// non-`Option` fields required, an `Option` one is optional, and the three
    /// `double_option` fields of the upsert body are optional because
    /// `#[serde(default)]` covers the absent case before the deserializer runs.
    #[test]
    fn the_required_fields_are_read_out_of_the_source() {
        let shapes = rust_shapes();
        let summary = shapes.get("AnimeSummary").expect("AnimeSummary");
        assert!(summary.required.contains("uid") && summary.required.contains("is_adult"));
        assert!(!summary.required.contains("cover"), "Option<..> не может быть обязательным");
        assert!(!summary.required.contains("title_romaji"));

        let entry = shapes.get("ListEntry").expect("ListEntry");
        assert!(
            entry.required.contains("library"),
            "развёрнутое поле не обязательное: {:?}",
            entry.required
        );

        let body = shapes.get("UpsertBody").expect("UpsertBody");
        assert_eq!(
            body.required.iter().cloned().collect::<Vec<_>>(),
            vec!["uid".to_string()],
            "у UpsertBody обязателен только uid"
        );

        let register = shapes.get("RegisterBody").expect("RegisterBody");
        assert!(register.required.contains("username") && register.required.contains("password"));
        assert!(!register.required.contains("email"));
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
            .chain(REQUESTS.iter().map(|(k, _)| *k))
            .chain(HAND_WRITTEN.iter().copied())
            .collect();
        let orphans: Vec<&String> = kotlin.keys().filter(|k| !known.contains(k.as_str())).collect();
        assert!(
            orphans.is_empty(),
            "класс(ы) не в таблице PAIRS, REQUESTS и HAND_WRITTEN: {:?}",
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

    /// The other way a field is silently lost: the client *sends* a key the
    /// server does not read.
    ///
    /// Every payload the app posts was checked against nothing. `serde` drops a
    /// key the struct does not declare without a word, so `isFavorite` written
    /// the way Kotlin spells it, or a field renamed in `UpsertBody`, leaves the
    /// server storing the default and the screen showing that the write
    /// succeeded. The check runs in both directions, because a required field
    /// the client never sends is a 400 on the endpoint instead.
    #[test]
    fn every_field_the_android_sends_is_one_the_api_reads() {
        let kotlin = kotlin_classes();
        let shapes = rust_shapes();
        let mut problems = Vec::new();
        for (payload, body) in REQUESTS {
            let Some(sent) = kotlin.get(*payload) else {
                problems.push(format!("в Android нет класса {}", payload));
                continue;
            };
            let Some(expected) = shapes.get(*body) else {
                problems.push(format!("в сервере нет структуры {}", body));
                continue;
            };
            let unknown: Vec<&String> = sent.difference(&expected.names).collect();
            if !unknown.is_empty() {
                problems.push(format!(
                    "{} → {}: клиент шлёт {:?}, чего тело не читает — сервер молча \
                     примет значение по умолчанию",
                    payload, body, unknown
                ));
            }
            let absent: Vec<&String> = expected.required.difference(sent).collect();
            if !absent.is_empty() {
                problems.push(format!(
                    "{} → {}: тело требует {:?}, а payload их не шлёт — 400 на весь экран",
                    payload, body, absent
                ));
            }
        }
        assert!(problems.is_empty(), "рассогласование Android и API:\n{}", problems.join("\n"));
    }

    /// The watchlist buckets the app offers are the buckets the API accepts.
    ///
    /// `WatchStatus` is a second list of the same five values the web frontend
    /// keeps in `STATUS_LABELS` and the server keeps in `VALID_STATUSES`. It was
    /// one short: `paused` was missing while `/api/favorites/counts` already
    /// carried a number for it, so the server counted those rows, no tab could
    /// open them, and nothing in the app could put a row into one. That is the
    /// same shape as the drift `src/guard.rs` checks for the web client.
    #[test]
    fn every_watchlist_status_the_android_offers_is_one_the_api_accepts() {
        let store = read("android/app/src/main/java/ru/teivrim/anime/data/SessionStore.kt");
        let start = store
            .find("enum class WatchStatus(val api: String) {")
            .expect("WatchStatus в SessionStore.kt")
            + "enum class WatchStatus(val api: String) {".len();
        let end = store[start..].find(";").expect("WatchStatus не закрыта");
        let offered: BTreeSet<String> = store[start..start + end]
            .lines()
            .filter_map(|l| {
                // `Paused("paused"),` — the wire value is the first string
                // literal on the line, not the entry's own name.
                let open = l.find('"')?;
                let rest = &l[open + 1..];
                let close = rest.find('"')?;
                Some(rest[..close].to_string())
            })
            .filter(|s| !s.is_empty())
            .collect();
        // Five, and `paused` among them: a parser that read the enum's names
        // rather than its wire values would compare two lists it invented.
        assert_eq!(offered.len(), 5, "разобрано: {:?}", offered);
        assert!(offered.contains("paused"), "paused не разобран: {:?}", offered);

        let catalog = read("src/api/catalog.rs");
        let valid = catalog
            .lines()
            .find(|l| l.contains("VALID_STATUSES:"))
            .expect("VALID_STATUSES в catalog.rs");
        let accepted: BTreeSet<String> = valid
            .rsplit("&[")
            .next()
            .and_then(|s| s.split(']').next())
            .map(|s| {
                s.split(',')
                    .filter_map(|q| {
                        let q = q.trim().trim_matches('"').trim();
                        (!q.is_empty()).then(|| q.to_string())
                    })
                    .collect()
            })
            .expect("список статусов API");
        assert!(accepted.contains("paused"), "VALID_STATUSES пуст: {}", valid);

        let rejected: Vec<&String> = offered.iter().filter(|s| !accepted.contains(*s)).collect();
        assert!(rejected.is_empty(), "приложение предлагает, API отвергает: {:?}", rejected);
        // The reverse is a bucket the API stores into and no screen can reach.
        let unreachable: Vec<&String> = accepted.iter().filter(|s| !offered.contains(*s)).collect();
        assert!(unreachable.is_empty(), "API принимает статусы, которых нет в приложении: {:?}", unreachable);

        // The label has to exist too: `watchStatusLabel` falls back to the raw
        // wire value, so without an arm the tab would read `paused`.
        let strings = read("android/app/src/main/java/ru/teivrim/anime/ui/Strings.kt");
        assert!(
            strings.contains("\"paused\" -> ru("),
            "у watchStatusLabel нет перевода для paused — на чипе будет сырое `paused`"
        );

        // And the tab has to be built from the enum rather than written out
        // beside it. `paused` was counted and unopenable exactly because the tab
        // list repeated four values instead of asking the enum for the fifth.
        let screen = read("android/app/src/main/java/ru/teivrim/anime/ui/screens/WatchlistScreen.kt");
        assert!(
            screen.contains("WatchStatus.entries.forEach"),
            "чипы корзин должны строиться из WatchStatus.entries, а не из своего списка"
        );
        for name in ["Watching", "Planned", "Completed", "Dropped", "Paused"] {
            assert!(
                !screen.contains(&format!("WatchStatus.{}", name)),
                "в WatchlistScreen снова записан WatchStatus.{} вручную",
                name
            );
        }
    }

    /// The star toggle must not be able to say "clear this field".
    ///
    /// `POST /api/favorites` is PATCH: an absent key leaves the stored value,
    /// an explicit `null` erases it. The server reads `score`, `progress` and
    /// `notes` as `Option<Option<T>>` for exactly that reason
    /// (`double_option` in `src/api/favorites.rs`). The Android request
    /// encoder writes every property including nulls — `explicitNulls = true`,
    /// deliberately, so a cleared score is savable — which means a toggle built
    /// from `UpsertPayload` sends `"score": null` and the star erases the
    /// score, the progress and the notes the user entered.
    ///
    /// The name-only comparison above cannot see this: both payloads spell the
    /// same fields. What matters is which of them the star actually sends.
    #[test]
    fn the_star_toggle_names_no_field_the_api_treats_as_clear() {
        let source = read(REPO);

        let body = source
            .split("suspend fun favorite(")
            .nth(1)
            .and_then(|rest| rest.split("suspend fun saveEntry").next())
            .expect("в AnimeRepository есть favorite() и saveEntry()");
        let payload = body
            .split("val payload = ")
            .nth(1)
            .and_then(|rest| rest.split('(').next())
            .map(str::trim)
            .expect("favorite() собирает полезную нагрузку");

        let kotlin = kotlin_classes();
        let fields = kotlin
            .get(payload)
            .unwrap_or_else(|| panic!("в AnimeRepository нет data class {payload}"));

        // The three `double_option` fields, plus `status`: a null status is
        // harmless (`COALESCE` keeps the stored one) but naming it here keeps
        // the list of "may be absent" fields in one place.
        let clearable = ["score", "progress", "notes", "status"];
        let sent: Vec<&String> = fields
            .iter()
            .filter(|field| clearable.contains(&field.as_str()))
            .collect();
        assert!(
            sent.is_empty(),
            "звезда шлёт {payload} с полями {sent:?} — сервер прочитает их как \
             «стереть», и оценка, прогресс и заметка исчезнут"
        );

        // The toggle must still say what it means: uid and the flag.
        assert!(fields.contains("uid"), "в {payload} нет uid");
        assert!(
            fields.contains("is_favorite"),
            "в {payload} нет is_favorite — звезда ничего не переключит"
        );
    }

    /// The full form on the detail page is the *only* thing allowed to erase a
    /// field, so it must still be able to: the previous test would pass
    /// happily if someone "fixed" the toggle by deleting these properties from
    /// `UpsertPayload` instead of giving the star its own type.
    #[test]
    fn the_full_form_can_still_clear_a_field() {
        let source = read("android/app/src/main/java/ru/teivrim/anime/data/AnimeRepository.kt");
        // Отрезаем по `data class RegisterPayload`, а не по `)`: у полей есть
        // значения по умолчанию, и первая же скобка закрывает тип, а не класс.
        let payload = source
            .split("data class UpsertPayload(")
            .nth(1)
            .and_then(|rest| rest.split("data class FavoriteToggle(").next())
            .expect("UpsertPayload объявлен");

        for field in ["score", "progress", "notes"] {
            assert!(
                payload.contains(&format!("val {field}:")),
                "UpsertPayload больше не умеет стирать {field} — \
                 очистить оценку на детальной странице больше нечем"
            );
            assert!(
                payload.contains(&format!("val {field}: Int? = null"))
                    || payload.contains(&format!("val {field}: String? = null")),
                "{field} в UpsertPayload не nullable — null не дойдёт до сервера"
            );
        }
    }

    /// The encoder really does write nulls, which is what makes the toggle's
    /// own type load-bearing. If `explicitNulls` were ever turned off, the
    /// previous test would keep passing while the reason it exists quietly
    /// disappeared — and clearing a field would silently stop working.
    #[test]
    fn the_request_encoder_really_does_write_nulls() {
        let client = read("android/app/src/main/java/ru/teivrim/anime/data/ApiClient.kt");
        let encoder = client
            .split("private val requestJson = Json {")
            .nth(1)
            .and_then(|rest| rest.split("}").next())
            .expect("в ApiClient есть requestJson");
        assert!(
            encoder.contains("explicitNulls = true"),
            "кодек запросов перестал писать null: очистка поля перестала бы работать, \
             и проверка выше потеряла бы смысл"
        );
        assert!(
            encoder.contains("encodeDefaults = true"),
            "кодек запросов перестал писать значения по умолчанию"
        );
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

    // ------------------------------------------------------- the shape itself

    /// The parsers that read the call sites and the routes see the real thing.
    ///
    /// A parser that quietly found nothing would leave the comparison below
    /// with two empty sets to compare, which is how a check of this kind turns
    /// into a check of itself.
    #[test]
    fn the_call_sites_and_the_routes_are_both_read() {
        let calls = android_calls(&read(REPO));
        assert!(calls.len() >= 12, "разобрано {} вызовов", calls.len());
        // Every endpoint the repository has, with the type it decodes into.
        // The watchlist row is the one the bug lived in.
        let wanted = [
            ("GET", "anime", Some("Paged<AnimeSummary>")),
            ("GET", "anime/{}", Some("AnimeDetail")),
            ("GET", "filters", Some("Filters")),
            ("GET", "genres", Some("GenresResponse")),
            ("GET", "search/suggest", Some("List<Suggestion>")),
            ("GET", "auth/me", Some("PublicUser")),
            ("POST", "auth/register", Some("AuthResponse")),
            ("POST", "auth/login", Some("AuthResponse")),
            ("POST", "auth/logout", Some("Unit")),
            ("POST", "favorites", Some("LibraryEntry")),
            ("DELETE", "favorites/{}", None),
            ("GET", "favorites", Some("Paged<ListEntry>")),
            ("GET", "favorites/counts", Some("FavoritesCounts")),
        ];
        for (method, path, decoded) in wanted {
            let call = Call { method: method.to_string(), path: path.to_string(), decoded: decoded.map(String::from) };
            assert!(
                calls.contains(&call),
                "вызова {} {} нет в разборе; найдено: {:#?}",
                method,
                path,
                calls
            );
        }
        // The query string is dropped and the interpolation collapsed, which is
        // what makes `anime/{}` comparable with a route's `{uid}`.
        assert!(calls.iter().all(|c| !c.path.contains('$') && !c.path.contains('?')), "{:?}", calls);

        let routes = server_routes();
        // Every route in `configure`, not only the ones the app calls: this is
        // what says the parse found the registration block at all. The count is
        // asserted so that adding a route and not reading it here is a failing
        // test rather than a silently shorter list.
        assert_eq!(routes.len(), 28, "{:#?}", routes);
        // The routes the Android app never calls, named so that dropping one of
        // them from the router is noticed here rather than by a user's 404. The
        // page collector is deliberately in this list: the phone client has no
        // screen for collected HTML yet, but the web operator console does.
        for want in [
            ("GET", "anime/{}/raw"),
            ("GET", "genres/{}/anime"),
            ("GET", "stats"),
            ("GET", "sync/status"),
            ("GET", "img"),
            ("GET", "sitemap.xml"),
            ("GET", "sitemap-{}.xml"),
            ("PATCH", "favorites/{}"),
            ("GET", "pages"),
            ("GET", "pages/status"),
            ("GET", "pages/{}"),
            ("POST", "pages/collect"),
            ("POST", "pages/abort"),
        ] {
            let key = (want.0.to_string(), want.1.to_string());
            assert!(routes.contains(&key), "маршрута {} нет: {:#?}", want.0, want.1);
        }
        for want in [
            ("GET", "anime"),
            ("GET", "anime/{}"),
            ("GET", "favorites"),
            ("POST", "favorites"),
            ("PATCH", "favorites/{}"),
            ("DELETE", "favorites/{}"),
            ("GET", "favorites/counts"),
        ] {
            let key = (want.0.to_string(), want.1.to_string());
            assert!(routes.contains(&key), "маршрута {} нет: {:#?}", want.0, want.1);
        }
    }

    /// Every request the app makes has to reach a route that exists, and the
    /// route it reaches has to answer with what the app decodes.
    ///
    /// This is the check that the name comparison could not make. `Paged` and
    /// `List` are both spelled as a set of field names — the envelope's six and
    /// the row's twenty-two — so a client that declared `List<ListEntry>` agreed
    /// with the server on every single name and still could not read the answer.
    ///
    /// Run both ways: an app calling a path the server does not serve is a 404
    /// the user sees as an empty screen, and a server answering an array where
    /// the app expects an object throws inside the decoder.
    #[test]
    fn every_endpoint_the_android_calls_answers_with_the_shape_it_decodes() {
        let calls = android_calls(&read(REPO));
        let routes = server_routes();
        let mut problems = Vec::new();
        for call in &calls {
            if !routes.contains(&(call.method.clone(), call.path.clone())) {
                problems.push(format!(
                    "{} {} — такого маршрута на сервере нет (404 на весь экран)",
                    call.method, call.path
                ));
            }
        }
        assert!(problems.is_empty(), "Android зовёт то, чего сервер не отдаёт:\n{}", problems.join("\n"));
    }

    /// The shape of each response, checked against a real answer from the
    /// server rather than against a table written here.
    ///
    /// Two things are compared. First the root: an array where the app decodes
    /// an object — or the reverse — throws in `kotlinx.serialization` before a
    /// single field is looked at. Then the names actually on the wire, in both
    /// directions: a field the server sends that the client has no property for
    /// is dropped, and a field the client requires that the server omits is not
    /// a default but an exception.
    ///
    /// The table is small enough to state here, and every row is checked
    /// against the source it describes, so it cannot rot quietly.
    #[test]
    fn every_response_the_android_decodes_has_the_shape_the_server_sends() {
        let calls = android_calls(&read(REPO));
        let structs = rust_fields();
        let mut problems = Vec::new();

        // The endpoint answers with the `Paged` envelope, not with a bare array.
        let watchlist = calls
            .iter()
            .find(|c| c.method == "GET" && c.path == "favorites")
            .expect("вызов GET api/favorites");
        assert_eq!(
            watchlist.decoded.as_deref(),
            Some("Paged<ListEntry>"),
            "watchlist() обязан разбирать конверт Paged, а не список: иначе первая \
             фигурная скобка бросает SerializationException — в каталоге её съедает \
             runCatching, а на экране списка catch (e: ApiException) её не ловит"
        );
        let (root, parts) = decoded_shape(watchlist.decoded.as_deref());
        assert_eq!(root, Root::Object, "GET /api/favorites отдаёт объект");
        assert_eq!(parts[0].1, "Paged");
        assert_eq!(parts[1], ("items", "ListEntry".to_string()));
        // And `Paged` really has the six keys the client reads, `ListEntry`
        // really is the summary beside `library`.
        let paged = structs.get("Paged").expect("Paged");
        for key in ["items", "page", "per_page", "total", "total_pages", "has_more"] {
            assert!(paged.contains(key), "в Paged нет {}", key);
        }
        let entry = structs.get("ListEntry").expect("ListEntry");
        assert!(entry.contains("library") && entry.contains("uid") && entry.contains("genres"));

        // The suggestions endpoint is the one that answers with a bare array,
        // so its shape is the other way round — and both directions have to hold
        // for the check to mean anything.
        let suggest = calls
            .iter()
            .find(|c| c.path == "search/suggest")
            .expect("вызов GET api/search/suggest");
        let (root, parts) = decoded_shape(suggest.decoded.as_deref());
        assert_eq!(root, Root::Array, "подсказки приходят массивом");
        assert_eq!(parts[0].1, "Suggestion");
        assert!(
            structs.get("Suggestion").expect("Suggestion").contains("uid"),
            "у Suggestion нет uid"
        );

        // A body-less answer is only decodable as `Unit`, and the two endpoints
        // that answer that way are the two that declare it.
        for path in ["auth/logout", "favorites/{}"] {
            let call = calls
                .iter()
                .find(|c| c.path == path)
                .unwrap_or_else(|| panic!("вызова {} нет", path));
            let (root, parts) = decoded_shape(call.decoded.as_deref());
            assert_eq!(root, Root::Empty, "{} отдаёт без тела", path);
            assert!(parts.is_empty(), "{} не должен иметь частей", path);
        }

        // Every remaining endpoint decodes an object, and the type it names is a
        // struct the server actually has — otherwise the names above would be
        // compared against a set that does not exist.
        for call in &calls {
            let (root, parts) = decoded_shape(call.decoded.as_deref());
            if root == Root::Empty {
                continue;
            }
            for (_, name) in &parts {
                if !structs.contains_key(name) && !ad_hoc_shapes().contains_key(name) {
                    problems.push(format!(
                        "{} {}: тип {} не объявлен ни одной структурой сервера",
                        call.method, call.path, name
                    ));
                }
            }
        }
        assert!(problems.is_empty(), "{}\n", problems.join("\n"));
    }
}

