//! Structural gate: views/components/modals must read data through the
//! backend seam (`services::backend::Backend`), never straight from
//! `data::mock`. Reaching past the seam is exactly the bug the seam exists
//! to prevent — a screen that "works" against mock data but silently breaks
//! (or never connects) once a real `Backend` impl lands.
//!
//! This is a plain filesystem/text scan, not a `syn`-based check: the crate
//! has no lib target (bin-only, see AGENTS.md), so an integration test here
//! cannot `use` crate items at all. Scanning source text is the only option
//! available at this layer, and it is enough to catch the pattern we care
//! about (`data::mock` / `mock::` reference-by-name).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Directories (relative to the crate root) that must stay seam-only.
const SCANNED_ROOTS: &[&str] = &["src/views", "src/components", "src/modals"];

/// No exceptions. `views/streams/notify.rs` was the last one and is now
/// seam-backed. Anything added back here needs a reason that survives review.
const ALLOWED_EXCEPTIONS: &[&str] = &[];

/// Recursively collect every `.rs` file under `dir`.
fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Strip a trailing `//` line comment (if any) so matches inside comments do
/// not count as violations. This is a simple substring split, not a real
/// tokenizer — sufficient here because none of the scanned files put `//`
/// inside a string literal ahead of real code on the same line.
fn code_part(line: &str) -> &str {
    match line.find("//") {
        Some(idx) => &line[..idx],
        None => line,
    }
}

fn references_mock(line: &str) -> bool {
    let code = code_part(line);
    code.contains("data::mock") || code.contains("mock::")
}

#[test]
fn views_components_and_modals_read_only_through_the_seam() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));

    let mut files = Vec::new();
    for root in SCANNED_ROOTS {
        collect_rs_files(&manifest_dir.join(root), &mut files);
    }
    assert!(
        !files.is_empty(),
        "expected to find .rs files under {SCANNED_ROOTS:?} — scan roots may be wrong"
    );

    let src_dir = manifest_dir.join("src");
    let mut violations: Vec<String> = Vec::new();

    for file in &files {
        let rel = file
            .strip_prefix(&src_dir)
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");

        if ALLOWED_EXCEPTIONS.contains(&rel.as_str()) {
            continue;
        }

        let Ok(contents) = fs::read_to_string(file) else {
            continue;
        };
        for (idx, line) in contents.lines().enumerate() {
            if references_mock(line) {
                violations.push(format!("{rel}:{} : {}", idx + 1, line.trim()));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "found {} reference(s) to data::mock outside the allowed exception \
         ({:?}) — views/components/modals must read through `services::backend::Backend`, \
         not `data::mock` directly:\n{}",
        violations.len(),
        ALLOWED_EXCEPTIONS,
        violations.join("\n")
    );
}

/// Every `connect()` call site must reconcile its result through
/// `apply_connect`, which hands the error back for rendering.
///
/// This exists because the previous fix looked complete and was not: the call
/// sites were changed from `if let Ok(..)` (drop the error) to
/// `tracing::error!` (log the error), which leaves the user-facing symptom
/// identical — a Connect button that does nothing, with no message and no
/// state change. A count comparison catches a fourth call site added later
/// that forgets to surface its failure.
#[test]
fn every_connect_call_site_reconciles_through_apply_connect() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));

    let mut files = Vec::new();
    for root in SCANNED_ROOTS {
        collect_rs_files(&manifest_dir.join(root), &mut files);
    }

    let src_dir = manifest_dir.join("src");
    let mut total_calls = 0usize;
    let mut violations: Vec<String> = Vec::new();

    // Compared PER FILE, not as a global total: a single tally lets a file that
    // drops its result pass because another file happens to contribute a spare
    // apply_connect line.
    for file in &files {
        let rel = file
            .strip_prefix(&src_dir)
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(contents) = fs::read_to_string(file) else {
            continue;
        };
        let mut calls = 0usize;
        let mut reconciles = 0usize;
        for line in contents.lines() {
            let code = code_part(line);
            if code.contains(".connect(") {
                calls += 1;
            }
            if code.contains("apply_connect(") {
                reconciles += 1;
            }
        }
        total_calls += calls;
        if calls != reconciles {
            violations.push(format!(
                "{rel}: {calls} connect() call site(s), {reconciles} apply_connect() reconcile(s)"
            ));
        }
    }

    assert!(
        total_calls > 0,
        "expected at least one connect() call site under {SCANNED_ROOTS:?} — scan may be wrong"
    );
    assert!(
        violations.is_empty(),
        "a connect result is being dropped or only logged, which renders as a button \
         that silently does nothing:\n{}",
        violations.join("\n")
    );
}

/// No scope-bound `spawn` in views, components or modals.
///
/// Dioxus drops a scope's tasks when the scope is removed, and most of this
/// tree is conditionally mounted: every popover, every modal, and the
/// Connection Manager itself, which is swapped for the studio shell the moment
/// a connect succeeds. A handler that spawns a seam call and then closes its
/// own popover kills the task at its first await. Nothing renders, nothing
/// errors, and the button reads as broken.
///
/// The mock cannot catch this. `apply_one` resolves on the first poll, so the
/// task finishes before the unmount can cancel it; only a backend that really
/// yields reaches the await. That is why this is a source rule rather than a
/// runtime test.
///
/// Seam writes use `spawn_forever` (root scope). Seam reads use `use_resource`
/// or `use_future`, which are tied to the component on purpose.
#[test]
fn views_components_and_modals_never_use_scope_bound_spawn() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));

    let mut files = Vec::new();
    for root in SCANNED_ROOTS {
        collect_rs_files(&manifest_dir.join(root), &mut files);
    }

    let src_dir = manifest_dir.join("src");
    let mut violations: Vec<String> = Vec::new();

    for file in &files {
        let rel = file
            .strip_prefix(&src_dir)
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(contents) = fs::read_to_string(file) else {
            continue;
        };
        for (idx, line) in contents.lines().enumerate() {
            let code = code_part(line);
            // `spawn_forever(` contains `spawn(`-adjacent text, so match the
            // bare call specifically.
            if code.contains("spawn(") && !code.contains("spawn_forever(") {
                violations.push(format!("{rel}:{} : {}", idx + 1, line.trim()));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "found {} scope-bound spawn(s). A conditionally-mounted component that \
         spawns a seam call and then unmounts loses the task at its first await, \
         so the action silently does nothing. Use spawn_forever for writes, or \
         use_resource / use_future for reads:\n{}",
        violations.len(),
        violations.join("\n")
    );
}

/// The part of `line` that runs only when the left side of a `&&` or `||`
/// allows it calls a hook. An empty closure (`use_signal(|| 0)`) is no
/// operator, and the next argument or statement is not part of either.
fn skips_a_hook(line: &str) -> bool {
    let code = code_part(line);
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut operators = code.match_indices("&&").chain(code.match_indices("||"));
    operators.any(|(at, op)| {
        let before = code[..at].trim_end();
        if op == "||" && (before.ends_with(['(', ',', '=', '{']) || before.ends_with("move")) {
            return false;
        }
        let mut depth = 0;
        let mut parts = code[at + op.len()..].split(|c| {
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                _ => {}
            }
            depth < 0 || (depth == 0 && matches!(c, ',' | ';'))
        });
        let right = parts.next().unwrap_or_default();
        right.match_indices("use_").any(|(i, _)| {
            let head = right[..i].trim_end_matches("try_");
            let call = right[i..].trim_start_matches(word);
            !head.ends_with(|c| word(c) || c == '.')
                && (call.starts_with('(') || call.starts_with("::<"))
        })
    })
}

/// No hook after `&&` or `||` in views, components or modals.
///
/// Dioxus finds a hook by its place in the call order. `draft || use_caps()`
/// skips the hook for a draft, so the next render of the same component
/// finds another hook in its place, panics, and the whole app unmounts with
/// all that is not saved. Call the hook first: `use_caps() || draft`.
#[test]
fn views_components_and_modals_never_skip_a_hook() {
    for bad in [
        "let ddl = draft || designer_caps(use_caps().as_ref()).ddl;",
        "    && try_use_context::<Memo<bool>>().is_some()",
        "if open && ready { use_effect(run) }",
    ] {
        assert!(skips_a_hook(bad), "{bad}");
    }
    for good in [
        "let ddl = designer_caps(use_caps().as_ref()).ddl || draft;",
        "let (a, b) = (use_signal(|| 0), use_signal(|| 1));",
        "let (a, b) = (x || y, use_caps());",
        "let run = move || state.use_index(1);",
        "let both = a && reuse_row(b); // || use_caps()",
    ] {
        assert!(!skips_a_hook(good), "{good}");
    }

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for root in SCANNED_ROOTS {
        collect_rs_files(&manifest_dir.join(root), &mut files);
    }
    assert!(!files.is_empty(), "no .rs files under {SCANNED_ROOTS:?}");
    let mut violations: Vec<String> = Vec::new();
    for file in &files {
        let contents = fs::read_to_string(file).expect("a source file reads");
        for (idx, line) in contents.lines().enumerate() {
            if skips_a_hook(line) {
                let file = file.display();
                violations.push(format!("{file}:{} : {}", idx + 1, line.trim()));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "found {} hook(s) after `&&` or `||`. The render that skips one unmounts the app. \
         Call the hook first:\n{}",
        violations.len(),
        violations.join("\n")
    );
}

/// No `use_action` in views, components or modals.
///
/// `use_action` hides the same scope-bound `spawn` the rule above bans, so
/// that scan cannot see it. It also cancels its running task on every new
/// call. For a seam write that is worse than a lost click: a second Save
/// drops a write that may already have reached the server, then sends it
/// again. Writes use `spawn_forever` and report into root-scope state.
#[test]
fn views_components_and_modals_never_use_use_action() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));

    let mut files = Vec::new();
    for root in SCANNED_ROOTS {
        collect_rs_files(&manifest_dir.join(root), &mut files);
    }

    let src_dir = manifest_dir.join("src");
    let mut violations: Vec<String> = Vec::new();

    for file in &files {
        let rel = file
            .strip_prefix(&src_dir)
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(contents) = fs::read_to_string(file) else {
            continue;
        };
        for (idx, line) in contents.lines().enumerate() {
            if code_part(line).contains("use_action") {
                violations.push(format!("{rel}:{} : {}", idx + 1, line.trim()));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "found {} use_action reference(s). use_action runs a scope-bound task and \
         cancels it on every new call, so a repeated Save can drop a committed \
         write and send it again. Use spawn_forever and write the result into \
         root-scope state:\n{}",
        violations.len(),
        violations.join("\n")
    );
}

/// Every `.rs` file under `src`, as (path from `src`, text without its
/// `#[cfg(test)] mod tests`). Files that are test modules whole are left out.
fn shipped_sources() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src, &mut files);
    assert!(!files.is_empty(), "no .rs files under {}", src.display());
    files
        .iter()
        .filter(|f| !f.ends_with("live.rs") && !f.ends_with("tests.rs"))
        .filter_map(|f| {
            let rel = f.strip_prefix(&src).ok()?.to_string_lossy();
            let text = fs::read_to_string(f).ok()?;
            let shipped = text.split("#[cfg(test)]\nmod tests").next()?;
            Some((rel.replace('\\', "/"), shipped.to_string()))
        })
        .collect()
}

/// The names of the types in `text` that derive `Debug` and hold a secret in
/// a plain `String`.
fn printable_secrets(text: &str) -> Vec<String> {
    const NAMES: &[&str] = &["password", "passphrase", "secret", "api_key"];
    let mut found = Vec::new();
    // `open`: a derive list that goes on over the next lines.
    let (mut derives, mut open, mut inside) = (false, false, None);
    for line in text.lines() {
        let code = code_part(line).trim();
        if inside.is_none() {
            if open || code.starts_with("#[derive(") {
                derives = (open && derives) || code.contains("Debug");
                open = !code.contains(")]");
                continue;
            }
            let head = ["struct ", "enum "].iter().find_map(|k| code.split_once(k));
            if let Some((_, rest)) = head.filter(|_| derives && code.contains('{')) {
                let name = rest.split([' ', '<']).next().unwrap_or_default();
                inside = Some(name.to_string());
            }
            // Another attribute or a comment can stand between.
            derives &= code.is_empty() || code.starts_with("#[");
        }
        let Some(name) = &inside else { continue };
        for part in code.split([',', '{', '}']) {
            let (field, kind) = part.split_once(':').unwrap_or_default();
            let field = field.trim().rsplit(' ').next().unwrap_or_default();
            if kind.contains("String") && NAMES.iter().any(|n| field.ends_with(n)) {
                found.push(format!("{name}.{field}"));
            }
        }
        if line.ends_with('}') && !line.starts_with(' ') {
            inside = None;
        }
    }
    found
}

/// A derived `Debug` prints every field, so a password in a `String` reaches
/// a log line through one `{:?}`. `Secret` in `models/admin/password.rs`
/// redacts itself.
#[test]
fn no_type_that_derives_debug_holds_a_secret_as_text() {
    let leaks = "#[derive(Clone, Debug)]\nstruct A {\n    pub password: Option<String>,\n}\n";
    let safe = "#[derive(Debug)]\nstruct B {\n    password: Secret,\n}\nstruct C {\n    secret: String,\n}\n";
    assert_eq!(printable_secrets(leaks), ["A.password"]);
    let more = "#[derive(\n    Clone,\n    Debug,\n)]\nenum E {\n    V { new_password: String },\n}\n#[derive(Debug)]\npub struct G { pub api_key: String }\n";
    assert_eq!(printable_secrets(more), ["E.new_password", "G.api_key"]);
    let after = "#[derive(Debug)]\nenum F {\n    A,\n}\nstruct H {\n    password: String,\n}\n";
    assert!(printable_secrets(after).is_empty());
    assert!(printable_secrets(safe).is_empty());

    let found: Vec<String> = shipped_sources()
        .iter()
        .flat_map(|(rel, text)| {
            printable_secrets(text)
                .into_iter()
                .map(move |f| format!("{rel}: {f}"))
        })
        .collect();
    assert!(
        found.is_empty(),
        "a secret in a String, in a type that derives Debug. Use `Secret`, or write `Debug` by hand:\n{}",
        found.join("\n")
    );
}

/// On NodeDB 0.7.0, `CREATE COLLECTION` over the name of a dropped collection
/// deletes its data for good, unless it runs inside a transaction. The
/// Designer sends it that way, so no other code builds one.
#[test]
fn only_the_designer_builds_a_create_collection() {
    let found: Vec<String> = shipped_sources()
        .iter()
        .filter(|(rel, _)| rel != "models/designer/ddl.rs" && !rel.starts_with("data/mock/"))
        .flat_map(|(rel, text)| {
            text.lines()
                .filter(|l| {
                    let words: Vec<&str> = code_part(l).split_whitespace().collect();
                    words.join(" ").contains("\"CREATE COLLECTION")
                })
                .map(move |l| format!("{rel}: {}", l.trim()))
        })
        .collect();
    assert!(
        found.is_empty(),
        "a CREATE COLLECTION outside the Designer can delete a dropped collection's data:\n{}",
        found.join("\n")
    );
}

/// A method of the real backend whose whole body is "not connected" is one
/// nobody wrote: the button it serves fails on every server. Transfer is the
/// exception, because its screen is hidden on NodeDB 0.7.0.
#[test]
fn no_method_of_the_real_backend_is_a_stub() {
    let found: Vec<String> = shipped_sources()
        .iter()
        .filter(|(rel, _)| {
            rel.starts_with("services/nodedb/") && rel != "services/nodedb/transfer.rs"
        })
        .flat_map(|(rel, text)| {
            let lines: Vec<&str> = text.lines().map(|l| code_part(l).trim()).collect();
            lines
                .windows(3)
                .filter(|w| {
                    w[0].ends_with('{')
                        && w[0].contains("->")
                        && w[1] == "Err(StudioError::NotConnected)"
                        && w[2] == "}"
                })
                .map(|w| format!("{rel}: {}", w[0]))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        found.is_empty(),
        "write the method, or hide what calls it:\n{}",
        found.join("\n")
    );
}

/// The window loads every sheet at once, so a class that two sheets style
/// with no scope changes the look of both areas, and the last sheet wins.
/// Scope it under the area, or keep one rule in a shared sheet.
#[test]
fn no_two_sheets_style_one_bare_class() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for entry in fs::read_dir(&assets).expect("assets").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".css") {
            continue;
        }
        let text = fs::read_to_string(entry.path()).expect("a sheet");
        let text: String = text
            .split("/*")
            .enumerate()
            .filter_map(|(i, part)| match i {
                0 => Some(part),
                _ => part.split_once("*/").map(|(_, rest)| rest),
            })
            .collect();
        for head in text
            .split('}')
            .filter_map(|rule| rule.split('{').nth_back(1))
        {
            for selector in head.split(',').map(str::trim) {
                let bare = selector.strip_prefix('.').is_some_and(|class| {
                    class
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
                });
                if bare {
                    owners
                        .entry(selector.to_string())
                        .or_default()
                        .insert(name.clone());
                }
            }
        }
    }
    assert!(owners.len() > 100, "the sheets did not parse");
    let shared: Vec<String> = owners
        .iter()
        .filter(|(_, sheets)| sheets.len() > 1)
        .map(|(class, sheets)| format!("{class}: {sheets:?}"))
        .collect();
    assert!(
        shared.is_empty(),
        "two sheets style:\n{}",
        shared.join("\n")
    );
}

/// A resource that reads a whole UI signal for its epoch runs again on every
/// write to that signal: each key typed in a search field sent the read
/// again and drew the list, and the field, anew. A memo of the epoch wakes
/// the resource only when the epoch moves.
#[test]
fn a_resource_reads_its_epoch_through_a_memo() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for root in SCANNED_ROOTS {
        collect_rs_files(&manifest_dir.join(root), &mut files);
    }
    let mut found: Vec<String> = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).expect("a source file reads");
        for (n, line) in text.lines().enumerate() {
            let code = code_part(line);
            // `epoch.0.read()` is fine: that signal holds the epoch alone.
            if code.contains("let _epoch") && code.contains(".read().") {
                found.push(format!("{}:{} : {}", file.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "read the epoch with `use_memo(move || ui.read().epoch)` outside the resource, \
         and call the memo inside it:\n{}",
        found.join("\n")
    );
}

/// Uses of a page's own `use_signal` inside a `spawn_forever` task, as
/// `line : name`. `try_read` and `try_write` answer for a dropped signal.
fn page_signals_in_tasks(source: &str) -> Vec<String> {
    let code: String = source
        .lines()
        .map(|l| format!("{}\n", code_part(l)))
        .collect();
    let names: Vec<&str> = code
        .lines()
        .filter_map(|l| {
            let (left, right) = l.trim().strip_prefix("let ")?.split_once('=')?;
            let name = left.trim().trim_start_matches("mut ").split(':').next()?;
            right.trim().starts_with("use_signal(").then(|| name.trim())
        })
        .collect();
    let mut found = Vec::new();
    for (at, call) in code.match_indices("spawn_forever(") {
        let mut depth = 1;
        let start = at + call.len();
        let end = code[start..]
            .find(|c| {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                depth == 0
            })
            .map_or(code.len(), |n| start + n);
        let task = &code[start..end];
        for name in &names {
            for (i, _) in task.match_indices(name) {
                let before = task[..i].chars().next_back();
                let after = task[i + name.len()..].trim_start();
                let whole = !before.is_some_and(|c| c.is_alphanumeric() || "_.".contains(c));
                let used = [
                    ".set(",
                    ".write()",
                    ".read()",
                    ".peek()",
                    ".with",
                    ".take()",
                    ".push(",
                    ".clear()",
                    ".toggle()",
                    "()",
                    "+= ",
                ]
                .iter()
                .any(|u| after.starts_with(u));
                if whole && used {
                    let line = code[..start + i].matches('\n').count() + 1;
                    found.push(format!("{line} : {name}"));
                }
            }
        }
    }
    found
}

/// No page signal in a `spawn_forever` task.
///
/// The task outlives the page. When the user leaves before the answer, the
/// page's signals are dropped, and `set`, `write`, `read` or `peek` on one
/// panics: the answer is lost, and with it a secret the server shows once.
/// Keep what the task writes in root-scope state (`state/`), or use
/// `try_write` when losing the write is fine.
#[test]
fn a_task_never_uses_a_signal_of_its_page() {
    let bad = "let mut minted = use_signal(|| None);\nspawn_forever(async move {\n  let r = f(1).await;\n  minted.set(r);\n});";
    assert_eq!(page_signals_in_tasks(bad), ["4 : minted"]);
    for good in [
        "let mut minted = use_signal(|| None);\nspawn_forever(async move { f().await });\nminted.set(None);",
        "let mut m = use_signal(|| 0);\nspawn_forever(async move { if let Ok(mut w) = m.try_write() { *w = 1; } });",
        "let mut ui = use_context::<Ui>();\nspawn_forever(async move { ui.set(1); });",
    ] {
        assert!(page_signals_in_tasks(good).is_empty(), "{good}");
    }

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for root in SCANNED_ROOTS {
        collect_rs_files(&manifest_dir.join(root), &mut files);
    }
    assert!(!files.is_empty(), "no .rs files under {SCANNED_ROOTS:?}");
    let mut violations: Vec<String> = Vec::new();
    for file in &files {
        let source = fs::read_to_string(file).expect("a source file reads");
        for hit in page_signals_in_tasks(&source) {
            violations.push(format!("{}:{hit}", file.display()));
        }
    }
    assert!(
        violations.is_empty(),
        "found {} page signal(s) inside spawn_forever. The page can be gone when the task \
         writes, and that panics. Move them to root-scope state:\n{}",
        violations.len(),
        violations.join("\n")
    );
}

/// A table with a class no sheet names has no padding and centred headers.
/// Use `dt`, the shared dense table.
#[test]
fn every_table_class_has_a_style() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let sheets: String = fs::read_dir(manifest_dir.join("assets"))
        .expect("the assets")
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "css"))
        .map(|p| fs::read_to_string(p).expect("a sheet reads"))
        .collect();
    let styled: std::collections::HashSet<&str> = sheets
        .split('.')
        .skip(1)
        .filter_map(|s| s.split(|c: char| !c.is_alphanumeric() && c != '-').next())
        .collect();
    let mut files = Vec::new();
    for root in SCANNED_ROOTS {
        collect_rs_files(&manifest_dir.join(root), &mut files);
    }
    let mut tables = 0;
    for file in &files {
        let source = fs::read_to_string(file).expect("a source file reads");
        for part in source.split("table { class: \"").skip(1) {
            tables += 1;
            let class = part.split(['"', ' ']).next().unwrap_or_default();
            assert!(
                styled.contains(class),
                "{}: no sheet styles the table class `{class}`. Use `dt`.",
                file.display()
            );
        }
    }
    assert!(tables > 0, "no table under {SCANNED_ROOTS:?}");
}

/// WebKit paints a bare `select` white, so its text cannot be read in the dark
/// theme. `select native` is the shared style that turns that off.
#[test]
fn every_select_has_the_native_style() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for root in SCANNED_ROOTS {
        collect_rs_files(&manifest_dir.join(root), &mut files);
    }
    let mut selects = 0;
    for file in &files {
        let source = fs::read_to_string(file).expect("a source file reads");
        for part in source.split(" select {").skip(1) {
            selects += 1;
            let class = part.split("class: ").nth(1).unwrap_or_default();
            let class = class.lines().next().unwrap_or_default();
            assert!(
                class.contains("\"select native"),
                "{}: a select has no `select native` class:{}",
                file.display(),
                part.lines().take(4).collect::<Vec<_>>().join("\n")
            );
        }
    }
    assert!(selects > 0, "no select under {SCANNED_ROOTS:?}");
}
