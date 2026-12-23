//! A test that reads the crate's own source.
//!
//! The rule this project cannot bend is that data arriving from outside —
//! AniList, Kitsu, Shikimori, an HTTP header, a query parameter — is never
//! unwrapped. The rule is easy to state and easy to break, and clippy will not
//! catch a violation: `unwrap` is not a lint, it is a method call.
//!
//! So it is checked mechanically on every `cargo test` instead of by review.
//! Every `.rs` file under `src/` is read, everything from its first
//! `#[cfg(test)]` on is discarded (test code is supposed to unwrap — a test
//! that cannot unwrap cannot assert), line comments are stripped so a comment
//! may talk about the rule, and what is left must be free of the panicking
//! calls listed in [`ALLOWED_EXPECTS`].
//!
//! The module is `#[cfg(test)]` at the declaration site in `main.rs`, so none of
//! this exists in the binary.

use std::path::{Path, PathBuf};

/// The only panicking calls allowed in production code, and why each is sound.
///
/// Matched on the message text, not on a line number, so moving code around
/// does not silently disarm the check.
const ALLOWED_EXPECTS: &[&str] = &[
    // `src/db/pool.rs`, in the `Deref`/`DerefMut` of the pool guard. The
    // `Option<Connection>` is filled by `Pool::take` and only `Drop` takes it
    // out again, and `Drop` cannot run while the guard is borrowed, so `None`
    // is unreachable for a live guard. Making the field a plain `Connection`
    // would need `Option::take` in `Drop` to appease the borrow checker, so
    // the invariant is real and is the reason these two calls are allowed.
    "connection already returned to pool",
];

/// This file is exempt, and only this one.
///
/// The scanner has to name the two patterns it forbids, so its own doc comment
/// contains them. It is exempt rather than rewritten because it holds no
/// production code at all — the `#[cfg(test)]` on its declaration in
/// `main.rs` is what guarantees that, and it is asserted by
/// `this_module_is_test_only`.
fn is_exempt(path: &Path) -> bool {
    path.file_name().map(|n| n == "guard.rs").unwrap_or(false)
}

/// The part of `path` that ships: everything before the first `#[cfg(test)]`,
/// with line comments removed.
fn production_lines(path: &Path) -> Vec<(usize, String)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim_start().starts_with("#[cfg(test)]") {
            break;
        }
        // A comment may name the forbidden calls in order to explain them.
        let code = match line.find("//") {
            Some(at) => &line[..at],
            None => line,
        };
        out.push((n + 1, code.to_string()));
    }
    out
}

/// Every `.rs` file under `src/`, sorted so a failure is reproducible.
fn source_files() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().map(|e| e == "rs").unwrap_or(false) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
    out.sort();
    out
}

/// Every `needle(...)` call on the line, with its argument text.
///
/// The character after the name decides: `_` means a different method with the
/// same prefix (`unwrap_or` is total and must not be reported as a panic), and
/// anything that is not `(` means the name is not a call at all. Whitespace
/// between the name and the paren is tolerated so a wrapped call is still
/// found.
fn calls_in(line: &str, needle: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut from = 0usize;
    while let Some(at) = line[from..].find(needle) {
        let start = from + at + needle.len();
        let rest = line[start..].trim_start();
        if !rest.starts_with('_') {
            if let Some(inner) = rest.strip_prefix('(') {
                let mut depth = 1i32;
                let mut end = None;
                for (i, ch) in inner.char_indices() {
                    match ch {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                end = Some(i);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(end) = end {
                    found.push(unquote(inner[..end].trim()));
                    from = start + 1 + end;
                    continue;
                }
            }
        }
        from = start;
    }
    found
}

/// `"msg"` and `msg` are the same expectation; compare them as the latter.
fn unquote(s: &str) -> String {
    s.trim_matches('"').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative(path: &Path) -> String {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        path.strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    /// The inventory this guard is built on, kept as a test of its own: a scan
    /// that silently finds no files would pass every other test here and mean
    /// nothing at all.
    #[test]
    fn the_scan_actually_finds_the_sources() {
        let files = source_files();
        assert!(
            files.len() > 20,
            "найдено {} файлов — обход src/ сломан",
            files.len()
        );
        assert!(files.iter().any(|p| p.ends_with("api/auth.rs")));
        assert!(files.iter().any(|p| p.ends_with("db/pool.rs")));
        for f in &files {
            assert!(
                !production_lines(f).is_empty(),
                "{} читается пустым",
                relative(f)
            );
        }
    }

    /// The headline result of the audit that produced this file: the 433
    /// `unwrap()` calls the queue counted live in test code, and no production
    /// path has one.
    #[test]
    fn production_code_never_unwraps() {
        let mut offenders: Vec<String> = Vec::new();
        for file in source_files().iter().filter(|p| !is_exempt(p)) {
            for (line_no, code) in production_lines(file) {
                // `unwrap_or`, `unwrap_or_default` and `unwrap_or_else` are
                // total functions, not panics, so only the bare call counts.
                for call in calls_in(&code, ".unwrap") {
                    offenders.push(format!("{}:{} {}", relative(file), line_no, call));
                }
            }
        }
        assert!(offenders.is_empty(), "unwrap() в рабочем коде:\n{}", offenders.join("\n"));
    }

    #[test]
    fn the_only_production_expects_are_the_allowlisted_ones() {
        let mut offenders: Vec<String> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for file in source_files().iter().filter(|p| !is_exempt(p)) {
            for (line_no, code) in production_lines(file) {
                for msg in calls_in(&code, ".expect") {
                    if !ALLOWED_EXPECTS.iter().any(|ok| ok == &msg) {
                        offenders.push(format!("{}:{} {}", relative(file), line_no, msg));
                    } else {
                        seen.push(format!("{}:{} {}", relative(file), line_no, msg));
                    }
                }
            }
        }
        assert!(offenders.is_empty(), "непроверенный expect():\n{}", offenders.join("\n"));
        assert!(!seen.is_empty(), "ни одного expect() — список ALLOWED_EXPECTS устарел");
    }

    /// The exemptions above are only sound while these files really are compiled
    /// away outside tests, so the claim is checked rather than assumed.
    #[test]
    fn this_module_is_test_only() {
        let main = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"))
            .expect("main.rs");
        for module in ["guard", "frontend_suite"] {
            assert!(
                main.contains(&format!("#[cfg(test)]\nmod {};", module)),
                "src/{}.rs обязан быть подключён через #[cfg(test)] mod {};",
                module,
                module
            );
        }
    }
}

/// The PowerShell tools and the contracts they are tested against.
///
/// These scripts are not run by `cargo test` — PowerShell cannot be a test
/// dependency of a Rust crate without adding one — so what is checked here is
/// the thing that *broke*: the signing test slices its subject out of the
/// upload script by two text markers, and if either moves the script fails at
/// run time, on the machine of whoever happens to be cutting a release, with a
/// message about a file they did not touch.
mod tools {
    use std::path::Path;

    fn read(rel: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("не прочитан {}: {}", path.display(), e))
    }

    /// Directory entries of a path in the crate, unsorted by the file system
    /// and sorted here, so a failure names the same two names on every machine.
    fn entries(rel: &str) -> Vec<String> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
        let mut out: Vec<String> = std::fs::read_dir(&path)
            .unwrap_or_else(|e| panic!("не прочитана папка {}: {}", path.display(), e))
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        out.sort();
        out
    }

    fn count(haystack: &str, needle: &str) -> usize {
        haystack.match_indices(needle).count()
    }

    /// `test-rustore-signing.ps1` extracts the DER reader out of
    /// `rustore-upload.ps1` between these two markers and evaluates it.
    ///
    /// The extraction is textual, so both markers have to be present exactly
    /// once and in that order. Renaming the function or moving the section
    /// comment would otherwise leave the test silently unable to run.
    #[test]
    fn the_signing_test_can_still_find_its_subject() {
        let upload = read("tools/rustore-upload.ps1");
        let test = read("tools/test-rustore-signing.ps1");

        let start = "function Read-DerLength";
        let end = "# ------------------------------------------------------------------- HTTP";
        assert_eq!(count(&upload, start), 1, "маркер начала встречается {} раз", count(&upload, start));
        assert_eq!(count(&upload, end), 1, "маркер конца встречается {} раз", count(&upload, end));
        assert!(
            upload.find(start) < upload.find(end),
            "блок парсера оказался после маркера конца — вырезается не то"
        );
        // The test has to ask for both, or it would throw on the first one it
        // cannot find and never mention the second.
        assert!(test.contains(start), "тест ищет другое имя функции");
        assert!(test.contains(end), "тест ищет другой маркер конца");
    }

    /// `test-favorites-patch.ps1` checks the watchlist against the API by hand.
    ///
    /// It read the answer as a bare array for one release after the endpoint
    /// became a `Paged` envelope, so every row's `uid` was `undefined` and the
    /// three read-path checks compared `$null` against values the script had
    /// just written. The shape itself is pinned in `api::tests`; what is checked
    /// here is that the script goes on reading the envelope.
    #[test]
    fn the_patch_test_reads_the_envelope_and_not_a_bare_array() {
        let script = read("tools/test-favorites-patch.ps1");
        assert!(
            script.contains("$page.items") && script.contains("$after.items"),
            "скрипт снова читает список как голый массив"
        );
        for line in script.lines() {
            let code = line.split('#').next().unwrap_or("").trim();
            if code.contains("Where-Object { $_.uid") {
                assert!(
                    code.contains(".items"),
                    "фильтр по uid идёт не по конверту: {}",
                    line
                );
            }
        }
    }

    // ------------------------------------------------------- build.gradle.kts

    /// The release build must never bake in a value nobody chose.
    ///
    /// `keystores/keystore.properties` is written by a script on one machine and
    /// hand-edited on the next, so "the file exists" and "the file says what the
    /// build needs" are two different questions. `Properties.getProperty` answers
    /// the second with null for an absent key, and `"\"${null}\""` interpolates to
    /// the four-letter string `null` — a perfectly valid build constant. The
    /// release APK would then point at a host called `null`, and the only symptom
    /// would be a DNS failure on every request, at runtime, on a user's phone.
    ///
    /// Gradle cannot run here (no JDK for the Android plugin, no SDK), so the
    /// check is on the source: every `getProperty` read that reaches a build
    /// constant has to name what it does without a value.
    #[test]
    fn no_build_constant_is_interpolated_from_a_property_that_may_be_absent() {
        let gradle = read("android/app/build.gradle.kts");

        // The address a release build talks to has to be written down in one
        // place, and both branches have to come from it.
        let default = "val DEFAULT_API_BASE_URL = \"https://anime.teivrim.ru/\"";

        // Every `getProperty("…")` read in the file, with the line it is on.
        let reads: Vec<(&str, usize)> = gradle
            .lines()
            .enumerate()
            .filter_map(|(n, l)| {
                let at = l.find("getProperty(\"")?;
                let rest = &l[at + "getProperty(\"".len()..];
                let close = rest.find('"')?;
                Some((&rest[..close], n + 1))
            })
            .collect();
        assert!(reads.len() >= 5, "разобрано {} чтений свойства", reads.len());

        for (key, line) in &reads {
            let source = gradle.lines().nth(line - 1).expect("строка прочитана");
            // The read must be resolved — `?: …`, or an explicit null check —
            // before it is used. The signing reads are handed straight to
            // Gradle's own setters, which reject null with a message naming the
            // key; only the interpolated constants have no such safety net.
            let interpolated = source.contains("${props.getProperty");
            if !interpolated {
                continue;
            }
            assert!(
                source.contains("?:") || source.contains("DEFAULT_API_BASE_URL"),
                "свойство `{}` на строке {} попадает в buildConfigField без запасного \
                 значения: если ключа нет в файле, туда попадёт строка \"null\"",
                key,
                line
            );
        }

        // And the fallback itself has to exist and be used by both branches, or
        // the guard above is guarding nothing.
        assert!(gradle.contains(default), "в build.gradle.kts нет DEFAULT_API_BASE_URL");
        let used = gradle.matches("DEFAULT_API_BASE_URL").count();
        assert_eq!(
            used, 3,
            "DEFAULT_API_BASE_URL упомянут {} раз: объявление и обе ветки release",
            used
        );

        // The value has to be https. Cleartext is blocked by the network security
        // config for every host except the emulator loopback, so a release build
        // pointing at http:// reaches nothing at all — and the failure is a
        // blocked connection rather than anything that names the setting.
        // The value is the text between the *second* and third quotes of the
        // declaration: the first pair belongs to the property name and the text
        // before `=`, and taking the pair after that lands on the next line's
        // own string.
        let url = gradle
            .lines()
            .find(|l| l.trim_start().starts_with("val DEFAULT_API_BASE_URL"))
            .and_then(|l| l.split("= \"").nth(1))
            .and_then(|rest| rest.split('"').next())
            .unwrap_or("");
        assert!(url.starts_with("https://"), "адрес релиза должен быть https: {}", url);

        // The template the script and the README point at has to carry the key,
        // or the guard is the only thing that ever mentions it.
        let template = read("android/keystores/keystore.properties.example");
        assert!(
            template.lines().any(|l| l.starts_with("apiBaseUrl=")),
            "в шаблоне keystore.properties нет apiBaseUrl"
        );
        // And the writer of that file has to write it: a key the script omits is
        // a key nobody gets by running the script they were told to run.
        let script = read("tools/make-keystore.ps1");
        assert!(
            script.contains("apiBaseUrl=$ApiBaseUrl"),
            "make-keystore.ps1 не пишет apiBaseUrl в файл"
        );
        assert!(
            script.contains("$ApiBaseUrl = \"https://anime.teivrim.ru/\""),
            "у make-keystore.ps1 нет адреса по умолчанию — и он разойдётся с build.gradle.kts"
        );
    }

    // ------------------------------------------------------- make-icons.ps1

    /// Splits a call's arguments on the commas that separate them.
    ///
    /// A comma inside `(`, `[` or `{`, or inside a string, belongs to the
    /// expression rather than to the argument list, so depth has to be tracked;
    /// otherwise `$g.DrawLine($pen, ($cx - $half), $top)` would count four
    /// arguments where there are three. Quoted strings are treated as opaque,
    /// which is enough here: the calls being counted are arithmetic, and a
    /// doubled quote inside one would only make the count higher, which fails
    /// the test rather than hiding anything.
    fn arg_count(inner: &str) -> usize {
        if inner.trim().is_empty() {
            return 0;
        }
        let (mut depth, mut commas, mut quote) = (0i32, 0usize, None);
        for ch in inner.chars() {
            match quote {
                Some(q) => {
                    if ch == q {
                        quote = None;
                    }
                }
                None => match ch {
                    '\'' | '"' => quote = Some(ch),
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' => depth -= 1,
                    ',' if depth == 0 => commas += 1,
                    _ => {}
                },
            }
        }
        commas + 1
    }

    /// The calls the icon script makes on its `GraphicsPath` that add geometry,
    /// as `(name, arguments, line)`.
    ///
    /// `$shape.Dispose()` is the only other call and is not one of them: a
    /// wrong argument count on `Dispose` wastes nothing, while a wrong one on
    /// `AddArc` drops a corner off the icon and writes the file anyway. Only
    /// the geometry builders are collected, and a builder that is not in
    /// [`known_arities`] is reported rather than passed over, so "not checked"
    /// and "checked and fine" cannot look the same.
    fn shape_calls(script: &str) -> Vec<(String, String, usize)> {
        let mut out = Vec::new();
        for (n, line) in script.lines().enumerate() {
            let code = line.split('#').next().unwrap_or("");
            let Some(at) = code.find("$shape.") else { continue };
            let rest = &code[at + "$shape.".len()..];
            let Some(open) = rest.find('(') else { continue };
            let name = rest[..open].to_string();
            if !(name.starts_with("Add") || name == "CloseFigure") {
                continue;
            }
            let mut depth = 0i32;
            let mut close = None;
            for (i, ch) in rest[open..].char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(open + i);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(close) = close {
                out.push((name, rest[open + 1..close].to_string(), n + 1));
            }
        }
        out
    }

    /// The arities `System.Drawing.Drawing2D.GraphicsPath` really declares.
    ///
    /// Read off the type by reflection rather than from documentation, so this
    /// is the table a call actually binds against on the machine that runs the
    /// script. Both the float and the integer overloads share an arity here,
    /// because PowerShell converts silently and the count is what decides
    /// whether anything binds at all.
    fn known_arities(method: &str) -> Option<&'static [usize]> {
        Some(match method {
            "AddArc" => &[3, 6],
            "AddEllipse" => &[1, 4],
            "AddLine" => &[2, 4],
            "AddRectangle" => &[1],
            "AddPolygon" => &[1],
            "AddBezier" => &[4, 8],
            "CloseFigure" => &[0],
            _ => return None,
        })
    }

    #[test]
    fn every_shape_call_in_the_icon_script_binds_to_an_overload_that_exists() {
        let script = read("tools/make-icons.ps1");
        let calls = shape_calls(&script);
        assert!(calls.len() >= 5, "разбор не нашёл вызовов: {} штук", calls.len());

        for (name, args, line) in &calls {
            let arities = match known_arities(name) {
                Some(a) => a,
                None => panic!("tools/make-icons.ps1:{}: {} — нет в таблице сверки", line, name),
            };
            let n = arg_count(args);
            assert!(
                arities.contains(&n),
                "tools/make-icons.ps1:{}: {}(...) передаёт {} аргументов, а у {} их {:?}\n    {}",
                line,
                name,
                n,
                name,
                arities,
                args
            );
        }
    }

    #[test]
    fn the_four_corners_are_four_arcs_in_order_around_the_square() {
        // A shape builder that silently drops one of these is not a crash, it
        // is an icon with a chamfered corner. Pinning the start angles is what
        // makes that a diff rather than something nobody sees.
        let script = read("tools/make-icons.ps1");
        let arcs: Vec<String> = shape_calls(&script)
            .into_iter()
            .filter(|(n, _, _)| n == "AddArc")
            .map(|(_, a, _)| a)
            .collect();
        assert_eq!(
            arcs.len(),
            4,
            "у скруглённого квадрата четыре угла:\n  {}",
            arcs.join("\n  ")
        );

        for (args, start) in arcs.iter().zip(["180", "270", "0", "90"]) {
            assert!(
                args.ends_with(&format!(", {}, 90", start)),
                "дуга должна начинаться с {} и идти на 90: {}",
                start,
                args
            );
        }
    }

    #[test]
    fn the_icon_script_stops_on_a_failed_method_call() {
        // Under the default preference a .NET method that cannot bind its
        // arguments raises a *statement* error: the script writes the PNG with
        // whatever the shape happens to be, prints the size, and exits 0. The
        // only symptom is the icon, so this line is what turns it into a
        // failure with the call site attached.
        let script = read("tools/make-icons.ps1");
        assert!(
            script.contains("$ErrorActionPreference = 'Stop'"),
            "make-icons.ps1 не прерывается на ошибке метода — битая иконка пишется молча"
        );
    }

    #[test]
    fn the_icon_script_covers_every_committed_icon() {
        // The launcher icons are per-density directories a build step reads by
        // name, and the web ones are referenced from the manifest. A density
        // added to the table but not to the tree, or a bitmap directory left
        // behind, both mean an icon nobody regenerates.
        //
        // `mipmap-anydpi-v26` is the one directory that is not in the table and
        // is not supposed to be: it holds the adaptive-icon XML, not a bitmap,
        // and GDI+ has nothing to draw for it. So the comparison is over the
        // directories that actually carry a launcher bitmap.
        let script = read("tools/make-icons.ps1");

        let declared: Vec<String> = script
            .lines()
            .skip_while(|l| !l.contains("$densities = [ordered]@{"))
            .skip(1)
            .take_while(|l| !l.contains("}"))
            .filter_map(|l| l.split('"').nth(1).map(|s| s.to_string()))
            .collect();
        assert!(!declared.is_empty(), "таблица плотностей не разобрана");

        let mut on_disk: Vec<String> = entries("android/app/src/main/res")
            .into_iter()
            .filter(|e| e.starts_with("mipmap-"))
            .filter(|d| {
                entries(&format!("android/app/src/main/res/{}", d)).contains(&"ic_launcher.png".to_string())
            })
            .collect();
        on_disk.sort();
        let mut expected: Vec<String> = declared.iter().map(|d| format!("mipmap-{}", d)).collect();
        expected.sort();
        assert_eq!(on_disk, expected, "плотности в скрипте и в android/ разошлись");

        // The table is written smallest first so the log reads in the order the
        // sizes go, and the sizes are the part that has to be right: a density
        // copied with its neighbour's number ships a blurry launcher icon that
        // nothing at build time can see.
        let sizes: Vec<i32> = script
            .lines()
            .skip_while(|l| !l.contains("$densities = [ordered]@{"))
            .skip(1)
            .take_while(|l| !l.contains("}"))
            .filter_map(|l| l.split('=').nth(1))
            .filter_map(|v| v.trim().parse().ok())
            .collect();
        assert_eq!(sizes.len(), declared.len(), "размеры плотностей не разобраны");
        for pair in sizes.windows(2) {
            assert!(pair[0] < pair[1], "плотности идут не по возрастанию: {:?}", sizes);
        }

        for name in ["icon-192.png", "icon-512.png", "icon-1024.png", "icon-maskable-512.png"] {
            assert!(entries("frontend/static").contains(&name.to_string()), "нет {}", name);
            assert!(
                script.contains(&format!("\"{}\"", name)),
                "{} лежит в репозитории, но скрипт его не рисует",
                name
            );
        }
    }
}

/// The frontend is plain JS with no build step and no type checker, so the
/// contracts it depends on — the i18n tables and the API field names — are
/// checked from here rather than in a browser. Its *behaviour* is checked
/// elsewhere: `src/frontend_suite.rs` runs the scripts in Node.
mod frontend {
    use std::collections::BTreeSet;
    use std::path::Path;

    /// Reads a file out of `frontend/`. The JS lives under `frontend/static/`
    /// while the two shells sit at the root, so the prefix is the caller's
    /// business rather than a guess made here.
    fn read(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("frontend").join(name);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("не прочитан {}: {}", path.display(), e))
    }

    fn read_static(name: &str) -> String {
        read(&format!("static/{}", name))
    }

    /// A file at the crate root — `README.md` and the Rust sources it is held
/// against, which are outside `frontend/`.
fn read_root(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("не прочитан {}: {}", path.display(), e))
}

/// Splits one `STRINGS` table out of `app.js`.
    ///
    /// The tables are the only nested block indented by twelve spaces in that
    /// file, which is what makes a textual split safe here. A change to the
    /// formatting of the file breaks this loudly rather than silently
    /// emptying the key list, because a missing `ru` table is an error.
    fn strings_table(source: &str, lang: &str) -> BTreeSet<String> {
        let open = format!("        {}: {{", lang);
        let start = source
            .find(&open)
            .unwrap_or_else(|| panic!("в app.js нет таблицы {}", lang))
            + open.len();
        let rest = &source[start..];
        // The table ends at the closing brace of the `STRINGS` object, which is
        // the only line indented by four spaces and holding `};`.
        let end = rest
            .find("\n    };")
            .unwrap_or_else(|| panic!("таблица {} не закрыта", lang));
        // Everything after the last key is the *next* language's opening line,
        // so the slice stops there.
        let body = match rest[..end].find("\n        en: {") {
            Some(cut) if lang == "ru" => &rest[..cut],
            _ => &rest[..end],
        };
        body.lines()
            .filter_map(|l| {
                // `key: 'value',` on one line. The key is an identifier, so
                // splitting on the first colon cannot run into a colon inside
                // the value, and a line without one is a comment.
                let key = l.trim().split(':').next()?.trim();
                let is_key = !key.is_empty()
                    && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && l.trim_start().starts_with(key);
                is_key.then(|| key.to_string())
            })
            .collect()
    }

    #[test]
    fn the_two_languages_define_exactly_the_same_keys() {
        // A key that exists in one language and not the other renders as the
        // raw key for half the visitors, and nothing in a browser reports it:
        // `I18n.t` falls back to Russian, then to the key itself.
        let app = read_static("app.js");
        let ru = strings_table(&app, "ru");
        let en = strings_table(&app, "en");
        assert!(!ru.is_empty() && !en.is_empty(), "таблицы пусты: ru={} en={}", ru.len(), en.len());

        let only_ru: Vec<&String> = ru.difference(&en).collect();
        let only_en: Vec<&String> = en.difference(&ru).collect();
        assert!(
            only_ru.is_empty(),
            "ключи есть только в ru: {:?}",
            only_ru
        );
        assert!(
            only_en.is_empty(),
            "ключи есть только в en: {:?}",
            only_en
        );
    }

    #[test]
    fn every_key_the_frontend_asks_for_is_defined_in_both_languages() {
        // `I18n.t('key')` with a literal is the common case, and a typo in one
        // of them is invisible until someone switches language.
        let app = read_static("app.js");
        let ru = strings_table(&app, "ru");
        let en = strings_table(&app, "en");

        let mut used: BTreeSet<String> = BTreeSet::new();
        for name in ["app.js", "catalog.js", "detail.js", "pages.js", "page.js", "collector.js"] {
            let source = read_static(name);
            for line in source.lines() {
                let code = line.split("//").next().unwrap_or("");
                let mut rest = code;
                while let Some(at) = rest.find("I18n.t(") {
                    rest = &rest[at + "I18n.t(".len()..];
                    let arg = rest.trim_start();
                    if let Some(inner) = arg.strip_prefix('\'') {
                        if let Some(end) = inner.find('\'') {
                            used.insert(inner[..end].to_string());
                        }
                    }
                    rest = arg;
                }
            }
        }
        assert!(used.len() > 40, "найдено {} ключей — разбор сломался", used.len());

        let missing: Vec<&String> = used
            .iter()
            .filter(|k| !ru.contains(*k) || !en.contains(*k))
            .collect();
        assert!(missing.is_empty(), "не переведены: {:?}", missing);
    }

    #[test]
    fn every_data_i18n_attribute_in_the_html_has_a_translation() {
        // The two shells are static, so their keys are enumerable here.
        let ru = strings_table(&read_static("app.js"), "ru");
        let en = strings_table(&read_static("app.js"), "en");
        let mut used: BTreeSet<String> = BTreeSet::new();
        for page in ["index.html", "anime.html", "pages.html", "page.html", "collector.html"] {
            let html = read(page);
            let mut rest = html.as_str();
            while let Some(at) = rest.find("data-i18n") {
                rest = &rest[at..];
                let Some(open) = rest.find('"') else { break };
                let Some(close) = rest[open + 1..].find('"') else { break };
                let key = &rest[open + 1..open + 1 + close];
                if key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !key.is_empty() {
                    used.insert(key.to_string());
                }
                rest = &rest[open + 1 + close..];
            }
        }
        assert!(used.len() >= 10, "найдено {} ключей разметки — разбор сломался", used.len());
        let missing: Vec<&String> = used.iter().filter(|k| !ru.contains(*k) || !en.contains(*k)).collect();
        assert!(missing.is_empty(), "не переведены в разметке: {:?}", missing);
    }

    /// The status values the frontend offers have to be the ones the API
    /// accepts, and both sides spell them out in their own file.
    #[test]
    fn the_watchlist_statuses_the_frontend_offers_are_the_ones_the_api_accepts() {
        // A status the UI offers but the API rejects turns "save" into a 400
        // with no obvious cause, and a status the API accepts but the UI never
        // offers is a bucket nobody can reach.
        // The UI list is `STATUS_LABELS` in app.js, which is the one place the
        // statuses are written down. `detail.js` builds its dropdown from it, so
        // a second copy no longer exists to drift.
        let app = read_static("app.js");
        let start = app
            .find("const STATUS_LABELS = {")
            .expect("STATUS_LABELS в app.js")
            + "const STATUS_LABELS = {".len();
        // Each entry is `name: { ru: '…', en: '…' },` on one line, so a naive
        // split on `}` would stop at the first value. The object ends at the
        // line that closes the declaration, which is the only `};` on its own.
        let end = app[start..]
            .find("\n    };")
            .expect("STATUS_LABELS не закрыта");
        let offered: BTreeSet<String> = app[start..start + end]
            .lines()
            .filter_map(|l| {
                let key = l.trim().split(':').next()?.trim();
                (!key.is_empty()
                    && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && l.trim_start().starts_with(key))
                .then(|| key.to_string())
            })
            .collect();
        // Five, and `paused` among them: the parser has to be reading the table
        // rather than something smaller, or the rest of the test compares two
        // lists it invented.
        assert!(offered.contains("paused"), "paused не разобран: {:?}", offered);
        assert_eq!(offered.len(), 5, "разобрано: {:?}", offered);
        assert!(
            read_static("detail.js")
                .contains("const STATUS_OPTIONS = Object.keys(App.statusLabels)"),
            "detail.js должен брать статусы из STATUS_LABELS, а не из своего списка"
        );

        // The catalogue's list chips are the same buckets, and they are the only
        // way a `paused` row is reachable now, so they have to come from the
        // same table too.
        let catalog = read_static("catalog.js");
        assert!(
            catalog.contains("Object.keys(App.statusLabels).map"),
            "catalog.js должен брать корзины из STATUS_LABELS"
        );
        assert!(
            catalog.contains("App.isListBucket(next.in_list)"),
            "catalog.js должен отбрасывать неизвестный in_list из ссылки"
        );

        let api = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api/catalog.rs"))
            .expect("catalog.rs");
        let valid = api
            .lines()
            .find(|l| l.contains("VALID_STATUSES:"))
            .expect("VALID_STATUSES в catalog.rs");
        // The line is `pub const VALID_STATUSES: &[&str] = &[...]`, so the
        // values are the part after the *last* `&[`.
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
        assert!(!accepted.is_empty(), "VALID_STATUSES пуст: {}", valid);

        let not_accepted: Vec<&String> = offered.iter().filter(|s| !accepted.contains(*s)).collect();
        assert!(not_accepted.is_empty(), "фронтенд предлагает, API отвергает: {:?}", not_accepted);

        // The reverse is a bucket the API stores into and no screen can ever
        // show, and a status row that counts towards a tab nobody can open.
        let unreachable: Vec<&String> = accepted.iter().filter(|s| !offered.contains(*s)).collect();
        assert!(
            unreachable.is_empty(),
            "API принимает статусы, которых нет в интерфейсе: {:?}",
            unreachable
        );
    }

    /// The sort chips on the catalogue and the `ORDER BY` whitelist.
    ///
    /// `order_clause` falls back to the default for anything it does not know,
    /// so a sort the UI offers but the API lacks is not an error: the chip
    /// appears to do nothing and the order silently stays the default. A sort
    /// the API has and the UI does not is the reverse, and just as quiet.
    #[test]
    fn every_sort_the_frontend_offers_is_one_the_api_orders_by() {
        let catalog = read_static("catalog.js");
        let start = catalog
            .find("const SORTS = [")
            .expect("SORTS в catalog.js")
            + "const SORTS = [".len();
        let end = catalog[start..].find("];").expect("SORTS не закрыт");
        let offered: BTreeSet<String> = catalog[start..start + end]
            .lines()
            .filter_map(|l| {
                // The entry is `['value', 'i18n_key'],` — the value is the first
                // quoted string, the second one is a translation key that
                // `I18n.t` is checked against separately.
                let mut parts = l.split('\'').skip(1);
                parts.next().map(String::from)
            })
            .collect();
        assert!(offered.len() >= 10, "разобрано: {:?}", offered);

        let api = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api/catalog.rs"),
        )
        .expect("catalog.rs");
        let accepted: BTreeSet<String> = api
            .lines()
            .filter(|l| l.contains("=> \"ORDER BY"))
            .filter_map(|l| l.split('"').nth(1).map(String::from))
            .collect();
        assert!(accepted.contains("title_ru"), "список сортировок не разобран");

        // `popularity` is the default arm of the match rather than a listed
        // one, so it is added back by hand — a chip for it is legitimate, and
        // the fallback is what would answer it anyway.
        let unknown: Vec<&String> = offered
            .iter()
            .filter(|s| !accepted.contains(*s) && s.as_str() != "popularity")
            .collect();
        assert!(unknown.is_empty(), "чип сортировки без ORDER BY в API: {:?}", unknown);
    }

    /// The catalogue filter keys are the parameter names of `ListQuery`.
    ///
    /// `deny_unknown_fields` is what turned the old `has_ru` typo into a 400
    /// that blanked the entire catalogue page, so a key the API does not know
    /// is the single most expensive kind of drift on this boundary. The check
    /// runs in both directions: an unknown key breaks the page, and a key nobody
    /// sends is a filter that cannot be used.
    #[test]
    fn every_catalogue_filter_key_is_a_parameter_the_api_accepts() {
        let catalog = read_static("catalog.js");
        let start = catalog
            .find("const defaults = () => ({")
            .expect("defaults в catalog.js")
            + "const defaults = () => ({".len();
        let end = catalog[start..].find("});").expect("defaults не закрыт");
        let sent: BTreeSet<String> = catalog[start..start + end]
            .lines()
            .filter_map(|l| {
                let key = l.split(':').next()?.trim();
                (!key.is_empty() && l.contains(':')).then(|| key.to_string())
            })
            .collect();
        assert!(sent.len() >= 10, "разобрано: {:?}", sent);

        let models = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/models.rs"),
        )
        .expect("models.rs");
        let query = models
            .split("pub struct ListQuery {")
            .nth(1)
            .and_then(|s| s.split('}').next())
            .expect("ListQuery в models.rs");
        let accepted: BTreeSet<String> = query
            .lines()
            .filter_map(|l| l.split("pub ").nth(1)?.split(':').next())
            .map(|k| k.trim().to_string())
            .collect();
        assert!(
            accepted.contains("has_russian") && accepted.contains("in_list"),
            "список параметров не разобран: {:?}",
            accepted
        );

        let unknown: Vec<&String> = sent.iter().filter(|k| !accepted.contains(*k)).collect();
        assert!(
            unknown.is_empty(),
            "фронтенд шлёт параметр, которого нет в ListQuery (даст 400 на всю страницу): {:?}",
            unknown
        );
    }

    /// The README is the fourth place the API is written down, and it is the
    /// one nobody compiles.
    ///
    /// The three that fail loudly are covered elsewhere: `models.rs` against the
    /// web client in `src/guard.rs`, against the Android app in
    /// `src/android_contract.rs`, and both clients against the two of them. A
    /// README is checked by nobody at all, and it is what a person writing a
    /// fourth client reads first — so a parameter that was renamed two rounds
    /// ago stays documented under its old name for as long as nobody notices,
    /// and the person who trusts it sends a request that 400s.
    #[test]
    fn the_readme_describes_the_api_the_code_implements() {
        let readme = read_root("README.md");
        let catalog = read_root("src/api/catalog.rs");
        let models = read_root("src/models.rs");

        // --- the filter parameters of `/api/anime` ---
        let section = readme
            .split("#### Параметры `/api/anime`")
            .nth(1)
            .and_then(|rest| rest.split("\n#### ").next())
            .expect("в README есть раздел «Параметры /api/anime»");
        // The parameter list ends at the `sort` line: everything after it is the
        // sort orders and then an example response, and reading `score` or
        // `popularity` as a filter parameter is the exact confusion the
        // comparison is supposed to prevent.
        let list = section
            .split("\n`sort`:")
            .next()
            .expect("в README есть раздел «Параметры /api/anime»");
        // `` `page`, `per_page` (до `MAX_PER_PAGE`), `q` … `` — the parameter is
        // always the *first* backticked word of its clause, and a clause may
        // carry a second in parentheses: `adult` (`no` / `only`) names one
        // parameter and two values, and reading `no` as a parameter is the same
        // confusion this check exists to prevent. So the first word of every
        // comma-separated clause is the parameter, and the rest is prose.
        let documented: BTreeSet<String> = list
            .split(',')
            .filter_map(|clause| {
                let first = clause.split('`').nth(1)?;
                let name = first.split([' ', '/']).next()?.trim();
                (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                    .then(|| name.to_string())
            })
            .collect();
        assert!(documented.len() >= 20, "разобрано {:?} параметров", documented);

        let query = models
            .split("pub struct ListQuery {")
            .nth(1)
            .and_then(|s| s.split('}').next())
            .expect("ListQuery в models.rs");
        let mut accepted: BTreeSet<String> = query
            .lines()
            .filter_map(|l| l.split("pub ").nth(1)?.split(':').next())
            .map(|k| k.trim().to_string())
            .collect();
        // The alias is a valid parameter too, so documenting either name passes.
        for alias in query
            .lines()
            .filter_map(|l| l.trim().strip_prefix("#[serde(alias = \"")?.split('"').next().map(str::to_string))
        {
            accepted.insert(alias);
        }
        assert!(accepted.contains("has_russian"), "список параметров не разобран: {:?}", accepted);

        let unknown: Vec<&String> = documented.iter().filter(|k| !accepted.contains(*k)).collect();
        assert!(
            unknown.is_empty(),
            "README обещает параметр, которого нет в ListQuery (даст 400): {:?}",
            unknown
        );
        // And the reverse: a filter nobody can find because the README forgot it.
        // The alias is deliberately absent — nobody should be told to use it.
        let aliases: BTreeSet<String> = query
            .lines()
            .filter_map(|l| l.trim().strip_prefix("#[serde(alias = \"")?.split('"').next().map(str::to_string))
            .collect();
        let undocumented: Vec<&String> = accepted
            .iter()
            .filter(|k| !documented.contains(*k) && !aliases.contains(*k))
            .collect();
        assert!(
            undocumented.is_empty(),
            "фильтр есть в API, но не описан в README: {:?}",
            undocumented
        );

        // --- the sort orders ---
        let sorts_section = readme
            .split("`sort`: ")
            .nth(1)
            // The list runs over several lines and ends at the blank line before
            // the next paragraph; taking one line would compare four sorts and
            // call the other sixteen undocumented.
            .and_then(|rest| rest.split("\n\n").next())
            .expect("в README есть список сортировок");
        let documented_sorts: BTreeSet<String> = sorts_section
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|t| !t.is_empty())
            .map(|t| t.to_string())
            .collect();
        assert!(documented_sorts.len() >= 15, "разобрано {:?} сортировок", documented_sorts);
        // `popularity` is the default arm of the match rather than a listed one,
        // so it is the one sort `order_clause` names without an arm — and it is
        // exactly the one a client needs to know is the default.
        // Only the *named* arms: `_ => "ORDER BY …"` is the fallback, not a sort a
        // client can ask for by that name. Taken from the left of the `=>`, which
        // is the sort itself, rather than from the right, which is the SQL.
        let mut accepted_sorts: BTreeSet<String> = catalog
            .lines()
            .filter(|l| l.contains("=> \"ORDER BY") && !l.trim_start().starts_with('_'))
            .filter_map(|l| l.split('"').nth(1).map(String::from))
            .collect();
        // `popularity` is the default arm rather than a listed one, so it is the
        // one sort `order_clause` does not name — and it is exactly the one a
        // client needs to know is the default, so it is added back by hand.
        accepted_sorts.insert("popularity".to_string());
        assert!(accepted_sorts.contains("title_ru"), "список сортировок не разобран");

        let bad_sort: Vec<&String> = documented_sorts.iter().filter(|s| !accepted_sorts.contains(*s)).collect();
        assert!(bad_sort.is_empty(), "README обещает сортировку, которой нет: {:?}", bad_sort);
        let missing_sort: Vec<&String> = accepted_sorts.iter().filter(|s| !documented_sorts.contains(*s)).collect();
        assert!(missing_sort.is_empty(), "сортировка есть в API, но не описана: {:?}", missing_sort);

        // --- the watchlist statuses ---
        let list_section = readme
            .split("`status`: ")
            .nth(1)
            .and_then(|rest| rest.split('\n').next())
            .expect("в README описан статус записи");
        let documented_statuses: BTreeSet<String> = list_section
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|t| !t.is_empty())
            .map(|t| t.to_string())
            .collect();
        let valid = catalog
            .lines()
            .find(|l| l.contains("VALID_STATUSES:"))
            .expect("VALID_STATUSES в catalog.rs");
        let accepted_statuses: BTreeSet<String> = valid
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
        // Five, and `paused` among them — the parser has to be reading the list
        // rather than something smaller.
        assert_eq!(accepted_statuses.len(), 5, "VALID_STATUSES разобран не полностью: {}", valid);
        assert!(accepted_statuses.contains("paused"), "paused не разобран: {}", valid);

        assert_eq!(
            documented_statuses, accepted_statuses,
            "README перечисляет статусы, расходящиеся с VALID_STATUSES"
        );
    }
}
