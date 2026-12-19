//! Source scan (Requirement 1 criteria 5 and 17).
//!
//! Domain_Core sources must not name filesystem, network, clock, or timer facilities outside
//! `#[cfg(test)]` code, and `Instant::now` may appear only in `mitm-clock`. The text is first
//! masked so that comments and string or character literals never match, then `#[cfg(test)]`
//! items are removed. The match is textual: a facility imported through a brace group such as
//! `use std::{fs}` is not seen, and review covers that gap.

use std::path::{Path, PathBuf};

use cargo_metadata::Package;

use crate::Context;
use crate::graph::DOMAIN_CRATES;
use crate::report::Violation;

/// Facilities that Domain_Core code must reach through a Port instead.
pub const DOMAIN_FORBIDDEN: &[&str] = &[
    "std::fs",
    "tokio::fs",
    "tokio::net",
    "SystemTime::now",
    "Instant::now",
    "tokio::time",
    "std::thread::sleep",
];

/// The only crate that may call `Instant::now`.
pub const CLOCK_CRATE: &str = "mitm-clock";

const MONOTONIC_READ: &str = "Instant::now";

/// Replaces comments and string or character literals with spaces, keeping newlines, so byte
/// offsets and line numbers stay the same.
pub fn mask_comments_and_literals(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut out[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    while i < bytes.len() {
        let rest = &bytes[i..];
        if rest.starts_with(b"//") {
            let end = rest
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |n| i + n);
            blank(&mut out, i, end);
            i = end;
        } else if rest.starts_with(b"/*") {
            let mut depth = 0usize;
            let mut j = i;
            while j < bytes.len() {
                if bytes[j..].starts_with(b"/*") {
                    depth += 1;
                    j += 2;
                } else if bytes[j..].starts_with(b"*/") {
                    depth -= 1;
                    j += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    j += 1;
                }
            }
            blank(&mut out, i, j);
            i = j;
        } else if let Some(end) = raw_string_end(bytes, i) {
            blank(&mut out, i, end);
            i = end;
        } else if rest[0] == b'"' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != b'"' {
                j += if bytes[j] == b'\\' { 2 } else { 1 };
            }
            let end = (j + 1).min(bytes.len());
            blank(&mut out, i, end);
            i = end;
        } else if rest[0] == b'\'' {
            match char_literal_end(bytes, i) {
                Some(end) => {
                    blank(&mut out, i, end);
                    i = end;
                }
                None => i += 1, // a lifetime
            }
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// End offset of a raw string literal starting at `start`, if one starts there.
fn raw_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start;
    if bytes.get(j) == Some(&b'b') {
        j += 1;
    }
    if bytes.get(j) != Some(&b'r') {
        return None;
    }
    if start > 0 && is_ident_byte(bytes[start - 1]) {
        return None;
    }
    j += 1;
    let hashes = bytes[j..].iter().take_while(|&&b| b == b'#').count();
    j += hashes;
    if bytes.get(j) != Some(&b'"') {
        return None;
    }
    let mut closing = vec![b'"'];
    closing.extend(std::iter::repeat_n(b'#', hashes));
    let body = j + 1;
    let found = bytes[body..]
        .windows(closing.len())
        .position(|window| window == closing.as_slice());
    Some(found.map_or(bytes.len(), |n| body + n + closing.len()))
}

/// End offset of a character literal starting at `start`, or `None` for a lifetime.
fn char_literal_end(bytes: &[u8], start: usize) -> Option<usize> {
    let next = *bytes.get(start + 1)?;
    if next == b'\\' {
        let close = bytes[start + 2..].iter().position(|&b| b == b'\'')?;
        return Some(start + 2 + close + 1);
    }
    let width = match next {
        0..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    };
    (bytes.get(start + 1 + width) == Some(&b'\'')).then_some(start + 2 + width)
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Blanks every item that follows a `#[cfg(test)]` attribute. Expects masked input.
pub fn blank_test_items(masked: &str) -> String {
    const ATTRIBUTE: &str = "#[cfg(test)]";
    let bytes = masked.as_bytes();
    let mut out = bytes.to_vec();
    let mut search = 0;
    while let Some(found) = masked[search..].find(ATTRIBUTE) {
        let start = search + found;
        let end = item_end(bytes, start + ATTRIBUTE.len());
        for byte in &mut out[start..end] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
        search = end.max(start + ATTRIBUTE.len());
    }
    String::from_utf8(out).unwrap_or_default()
}

/// End of the item that begins at `from`: after its closing brace, or after a top-level `;`.
fn item_end(bytes: &[u8], from: usize) -> usize {
    let mut nesting = 0usize;
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'(' | b'[' => nesting += 1,
            b')' | b']' => nesting = nesting.saturating_sub(1),
            b';' if nesting == 0 => return i + 1,
            b'{' if nesting == 0 => {
                let mut depth = 0usize;
                while i < bytes.len() {
                    match bytes[i] {
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                return i + 1;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                return bytes.len();
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

/// Lines (1-based) and patterns found in the non-test code of `source`.
pub fn find_forbidden<'a>(source: &str, patterns: &[&'a str]) -> Vec<(usize, &'a str)> {
    let code = blank_test_items(&mask_comments_and_literals(source));
    let mut hits = Vec::new();
    for (index, line) in code.lines().enumerate() {
        for &pattern in patterns {
            let mut from = 0;
            while let Some(found) = line[from..].find(pattern) {
                let at = from + found;
                let before_ok = at == 0 || !is_ident_byte(line.as_bytes()[at - 1]);
                let after = at + pattern.len();
                let after_ok = after >= line.len() || !is_ident_byte(line.as_bytes()[after]);
                if before_ok && after_ok {
                    hits.push((index + 1, pattern));
                    break;
                }
                from = at + pattern.len();
            }
        }
    }
    hits
}

fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::path);
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, files)?;
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
    Ok(())
}

/// Scans every `.rs` file under the `src` directory of `package`.
fn scan_package(
    context: &Context,
    package: &Package,
    patterns: &[&str],
    rule: &str,
) -> Vec<Violation> {
    let name = package.name.as_str();
    let manifest = package.manifest_path.as_std_path();
    let Some(crate_dir) = manifest.parent() else {
        return Vec::new();
    };
    let mut files = Vec::new();
    if let Err(error) = rust_files(&crate_dir.join("src"), &mut files) {
        return vec![Violation::new(
            relative(&context.root, crate_dir),
            rule,
            format!("cannot list sources of {name}: {error}"),
        )];
    }
    let mut violations = Vec::new();
    for file in files {
        let shown = relative(&context.root, &file);
        match std::fs::read_to_string(&file) {
            Ok(source) => {
                for (line, pattern) in find_forbidden(&source, patterns) {
                    violations.push(Violation::new(
                        &shown,
                        rule,
                        format!("line {line}: {name} uses {pattern} outside #[cfg(test)]"),
                    ));
                }
            }
            Err(error) => violations.push(Violation::new(
                &shown,
                rule,
                format!("cannot read source of {name}: {error}"),
            )),
        }
    }
    violations
}

fn relative(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root).unwrap_or(path).to_path_buf()
}

/// Runs the Domain_Core source scan and the workspace-wide `Instant::now` scan.
pub fn check_sources(context: &Context) -> Vec<Violation> {
    let mut violations = Vec::new();
    for package in context.metadata.workspace_packages() {
        let name = package.name.as_str();
        if DOMAIN_CRATES.contains(&name) {
            violations.extend(scan_package(
                context,
                package,
                DOMAIN_FORBIDDEN,
                "domain-source-scan",
            ));
        } else if name != CLOCK_CRATE {
            violations.extend(scan_package(
                context,
                package,
                &[MONOTONIC_READ],
                "instant-now-only-in-clock",
            ));
        }
    }
    violations
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(source: &str) -> Vec<(usize, &'static str)> {
        find_forbidden(source, DOMAIN_FORBIDDEN)
    }

    #[test]
    fn forbidden_path_in_code_is_found_with_its_line() {
        let source = "fn a() {}\nuse std::fs::File;\n";
        assert_eq!(hits(source), [(2, "std::fs")]);
    }

    #[test]
    fn comments_and_literals_do_not_match() {
        let source = "// std::fs\n/* tokio::net */\nlet s = \"Instant::now\";\nlet r = r#\"std::thread::sleep\"#;\n/// SystemTime::now\n";
        assert!(hits(source).is_empty());
    }

    #[test]
    fn cfg_test_module_and_item_are_skipped() {
        let source = "#[cfg(test)]\nmod tests {\n    use std::fs;\n    fn f() { let _ = tokio::net::x; }\n}\n#[cfg(test)]\nuse tokio::time;\nfn live() {}\n";
        assert!(hits(source).is_empty());
    }

    #[test]
    fn code_after_cfg_test_module_is_still_scanned() {
        let source = "#[cfg(test)]\nmod tests {}\nfn f() { Instant::now(); }\n";
        assert_eq!(hits(source), [(3, "Instant::now")]);
    }

    #[test]
    fn identifier_prefix_does_not_match() {
        assert!(hits("use my_std::fs;\nuse tokio::fsx;\n").is_empty());
    }

    #[test]
    fn lifetimes_do_not_start_a_literal() {
        let source = "fn f<'a>(x: &'a str) { std::thread::sleep(d); }\n";
        assert_eq!(hits(source), [(1, "std::thread::sleep")]);
    }

    #[test]
    fn std_net_is_not_forbidden() {
        assert!(hits("use std::net::SocketAddr;\n").is_empty());
    }

    #[test]
    fn instant_now_outside_the_clock_crate_is_found() {
        assert_eq!(
            find_forbidden("fn f() { Instant::now(); }\n", &[MONOTONIC_READ]),
            [(1, "Instant::now")]
        );
    }

    #[test]
    fn real_workspace_passes_source_scan() {
        let context = crate::load_context().expect("context");
        let found = check_sources(&context);
        assert!(found.is_empty(), "{found:?}");
    }
}
