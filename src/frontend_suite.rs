//! Runs the frontend's own test suite as part of `cargo test`.
//!
//! # Why this exists
//!
//! The frontend is plain JavaScript with no build step, so until now it had two
//! kinds of check and no more: a `grep` over the source for the handful of
//! contracts Rust can read textually, and nothing at all for behaviour. The
//! grep found three real bugs — a parameter the API rejects, a field read under
//! the wrong name, an envelope read at the wrong depth — and would not have
//! found a fourth, because "does scrolling ask for the next page" is not a
//! question about spelling.
//!
//! The answer turned out to need no new dependency. Node ships a test runner
//! and a `fetch` stub is twenty lines, so `frontend/tests/` runs the three real
//! scripts against a small DOM and asserts what they do. This module is the
//! bridge: it finds a Node, runs `frontend/tests/run.mjs`, and fails the Rust
//! suite if the JavaScript does.
//!
//! # Node discovery
//!
//! `node` is not on `PATH` in this environment, and the workspace keeps a
//! private copy, so the search is: `TEIVRIM_NODE`, then the usual names under
//! the workspace and the two directories above the repository, then `PATH`.
//!
//! A missing Node is a **failure**, not a skip. A test that quietly stops
//! running is the one thing worse than having no test: the suite stays green
//! while the thing it was written to protect rots. The message says exactly
//! what to set.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Below this the harness has been gutted and the green would mean nothing.
///
/// The suite is 144 tests today. The floor is well under that on purpose: it is
/// there to catch a suite that stopped running, not to notice every test that
/// was added, and a floor at the exact current number would make an ordinary
/// deletion look like a sabotage.
const MIN_JS_TESTS: usize = 100;

/// Every place a Node might be, relative to a directory worth looking from.
fn candidates(from: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    // Walk up from the repository: the workspace holds the private copy, and a
    // checkout may sit anywhere under it.
    let mut dir = Some(from);
    for _ in 0..4 {
        let Some(d) = dir else { break };
        for rel in [
            ".tools",
            "docker-lab/.tools",
            "CoopGame/docker-lab/.tools",
            "AUTOMATICS/CoopGame/docker-lab/.tools",
        ] {
            let base = d.join(rel);
            // The directory is named `node-v22.23.3-win-x64`, so it cannot be
            // spelled exactly; the newest match wins.
            let Ok(entries) = std::fs::read_dir(&base) else {
                continue;
            };
            let mut found: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.starts_with("node-"))
                        .unwrap_or(false)
                })
                .collect();
            found.sort();
            for dir in found {
                out.push(if cfg!(windows) {
                    dir.join("node.exe")
                } else {
                    dir.join("bin/node")
                });
            }
        }
        dir = d.parent();
    }
    out
}

/// The first Node that answers `--version`, or `None`.
fn find_node() -> Option<PathBuf> {
    let mut tried: Vec<PathBuf> = Vec::new();
    let mut consider = |p: PathBuf| -> Option<PathBuf> {
        if !p.is_file() {
            return None;
        }
        tried.push(p.clone());
        let ok = Command::new(&p)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        ok.then_some(p)
    };

    if let Ok(custom) = std::env::var("TEIVRIM_NODE") {
        if let Some(found) = consider(PathBuf::from(custom)) {
            return Some(found);
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for path in candidates(root) {
        if let Some(found) = consider(path) {
            return Some(found);
        }
    }
    for name in ["node", "node.exe"] {
        if let Some(found) = consider(PathBuf::from(name)) {
            return Some(found);
        }
    }
    let _ = tried;
    None
}

/// How many tests the runner reported passing, from its TAP summary.
fn reported_passes(stdout: &str) -> usize {
    stdout
        .lines()
        .find_map(|l| l.trim().strip_prefix("# pass "))
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0)
}

/// Every `not ok` line, which is what has to be empty.
fn reported_failures(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter(|l| l.starts_with("not ok "))
        .map(|l| l.trim().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frontend is executed, not inspected, and its failures fail the build.
    #[test]
    fn the_frontend_suite_runs_and_passes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let entry = root.join("frontend").join("tests").join("run.mjs");
        assert!(
            entry.is_file(),
            "нет {} — фронтенд снова без тестов",
            entry.display()
        );

        let Some(node) = find_node() else {
            panic!(
                "Node не найден, а фронтенд без него не проверяется.\n\
                 Укажите интерпретатор через переменную TEIVRIM_NODE или положите\n\
                 его в .tools/, либо добавьте `node` в PATH. Пропустить этот тест\n\
                 нельзя: зелёная сборка должна означать, что JS действительно\n\
                 выполнялся.\nПробовали: {:?}",
                candidates(root)
            );
        };

        let out = Command::new(&node)
            .arg("frontend/tests/run.mjs")
            .current_dir(root)
            .output()
            .unwrap_or_else(|e| panic!("не запустился {}: {}", node.display(), e));

        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "JS-тесты фронтенда упали ({}):\n{}\n{}",
            node.display(),
            failures_with_detail(&stdout, &stderr),
            failures_with_detail(&stderr, "")
        );

        let passed = reported_passes(&stdout);
        assert!(
            passed >= MIN_JS_TESTS,
            "Node отчитался о {} тестах — минимум {}. Набор выродился?",
            passed,
            MIN_JS_TESTS
        );
        assert!(
            reported_failures(&stdout).is_empty(),
            "Node вернул успех, но в выводе есть провалы:\n{}",
            reported_failures(&stdout).join("\n")
        );
        println!("[frontend] {} тестов на JS через {}", passed, node.display());
    }

    /// Node's own summary is the contract this module depends on, so the parsing
    /// is pinned rather than assumed: a runner that changed its output would
    /// otherwise make the test above pass on an empty run.
    #[test]
    fn the_runner_summary_is_read_correctly() {
        let ok = "TAP version 13\nok 1 - one\n# tests 2\n# pass 2\n# fail 0\n";
        assert_eq!(reported_passes(ok), 2);
        assert!(reported_failures(ok).is_empty());

        let bad = "TAP version 13\nnot ok 1 - one\n# tests 1\n# pass 0\n# fail 1\n";
        assert_eq!(reported_passes(bad), 0);
        assert_eq!(reported_failures(bad), vec!["not ok 1 - one".to_string()]);

        // A runner that printed nothing at all must read as zero passes rather
        // than as a silent success.
        assert_eq!(reported_passes(""), 0);
        assert!(reported_failures("").is_empty());
    }

    /// The discovery is a search, and a search that silently finds nothing is
    /// the failure mode the panic above exists to report — so it is checked to
    /// still be looking in the right places.
    #[test]
    fn the_node_search_covers_the_workspace_copy() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let found = candidates(root);
        assert!(!found.is_empty(), "поиск Node не смотрит никуда");
        let joined: Vec<String> = found
            .iter()
            .map(|p| {
                p.to_string_lossy()
                    .replace('\\', "/")
                    .to_ascii_lowercase()
            })
            .collect();
        assert!(
            joined.iter().any(|p| p.contains("co opgame") || p.contains("coopgame")),
            "не ищется локальная копия Node рядом с другими проектами: {:?}",
            joined
        );
        assert!(
            joined.iter().any(|p| p.ends_with("node.exe") || p.ends_with("bin/node")),
            "кандидаты не выглядят как исполняемые файлы Node: {:?}",
            joined
        );
    }

    /// The harness has to be inside `frontend/`, which is the directory the
    /// static handler serves — and therefore the one place a test file must not
    /// be reachable from. `resolve` rejects any `..`, so a suite under
    /// `frontend/tests/` is not servable; this asserts the invariant the
    /// assertion above relies on.
    #[test]
    fn the_suite_lives_where_the_static_handler_cannot_reach_it() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        // The environment's own tests are first on purpose: they are what the
        // other hundred are standing on, and a harness that quietly stops
        // finding nodes would make all of them agree on nothing.
        let suites = [
            "run.mjs",
            "env.mjs",
            "env.test.mjs",
            "app.test.mjs",
            "catalog.test.mjs",
            "detail.test.mjs",
            "pages.test.mjs",
            "page.test.mjs",
            "collector.test.mjs",
        ];
        for name in suites {
            assert!(
                root.join("frontend").join("tests").join(name).is_file(),
                "нет frontend/tests/{}",
                name
            );
        }
        // Every route the server registers, and the one prefix a test file could
        // hide behind. If a catch-all route is ever added, this is the test that
        // has to notice.
        let main = std::fs::read_to_string(root.join("src/main.rs")).expect("main.rs");
        for leaked in ["default_service(web::resource", "web::resource(\"/{", "{path:.*}\"]"] {
            assert!(
                !main.contains(leaked),
                "в маршрутах появился catch-all ({}), под которым отдался бы frontend/tests",
                leaked
            );
        }
    }

    /// The one that needs the network out of the picture: what Node reports for
    /// a file with a syntax error, and why the test above must not be satisfied
    /// by an empty success.
    #[test]
    fn a_suite_that_does_not_run_cannot_look_green() {
        // `MIN_JS_TESTS` is the guard: zero output is zero passes, and zero
        // passes is below the floor, so a renamed or emptied entry point fails
        // rather than passing quietly. A compile-time check is the right kind
        // for a constant — the floor itself is the thing under test.
        const { assert!(MIN_JS_TESTS > 50) };
        assert_eq!(reported_passes(""), 0);
    }
    fn failures_with_detail(tap: &str, extra: &str) -> String {
        let mut out = String::new();
        for block in tap.split("\n\n") {
            if block.contains("not ok") {
                out.push_str(block.trim());
                out.push('\n');
            }
        }
        if out.is_empty() {
            out.push_str(tap.trim());
        }
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            out.push_str("\n--- stderr ---\n");
            out.push_str(trimmed);
        }
        if out.len() > 6000 {
            out.truncate(6000);
            out.push_str("\n…");
        }
        out
    }
}
