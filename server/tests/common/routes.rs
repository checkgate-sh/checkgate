//! The server's routes, read from its source (no database needed). Shared by
//! the authorization matrix and the audit coverage test.

use std::collections::BTreeSet;
use std::path::Path;

/// `(METHOD, path, file)` for every `.route("…", method(…)…)` call under
/// `server/src`, test modules included (see [`TEST_ONLY_ROUTES`]). Whole files
/// are scanned, so a route cannot hide after a `#[cfg(test)]` module.
pub fn scan_routes() -> BTreeSet<(String, String, String)> {
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    let mut routes = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let name = file.strip_prefix(&src).unwrap().display().to_string();
        let bytes = text.as_bytes();
        let mut from = 0;
        while let Some(found) = text[from..].find(".route(") {
            let start = from + found;
            from = start + ".route(".len();
            let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
            if text[line_start..start].trim_start().starts_with("//") {
                continue;
            }
            let mut i = from;
            while bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            assert_eq!(
                bytes[i], b'"',
                "{name}: `.route(` whose path is not a string literal; the matrix cannot see it"
            );
            let end = i + 1 + text[i + 1..].find('"').unwrap();
            let path = &text[i + 1..end];
            // The method-router argument: up to the `)` closing `.route(`.
            let mut depth = 1;
            let mut j = end + 1;
            while depth > 0 {
                match bytes[j] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            let arg = &text[end + 1..j - 1];
            let mut methods = 0;
            for method in ["get", "post", "put", "patch", "delete"] {
                let needle = format!("{method}(");
                let mut k = 0;
                while let Some(pos) = arg[k..].find(&needle) {
                    let at = k + pos;
                    let prev = arg[..at].chars().next_back();
                    if !prev.is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
                        routes.insert((method.to_uppercase(), path.to_string(), name.clone()));
                        methods += 1;
                    }
                    k = at + needle.len();
                }
            }
            assert!(
                methods > 0,
                "{name}: route {path} uses a method router the scanner does not know"
            );
            from = j;
        }
    }
    routes
}
