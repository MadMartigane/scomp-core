//! Pure-Rust anti-drift guardrails for the admin UI, design tokens, CSP, and docs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

const REQUIRED_CONTRAST_PAIRS: [(&str, &str); 22] = [
    ("--color-text-primary", "--color-bg-canvas"),
    ("--color-text-primary", "--color-bg-surface"),
    ("--color-text-primary", "--color-bg-elevated"),
    ("--color-text-primary", "--color-bg-inset"),
    ("--color-text-secondary", "--color-bg-canvas"),
    ("--color-text-secondary", "--color-bg-surface"),
    ("--color-text-secondary", "--color-bg-elevated"),
    ("--color-text-muted", "--color-bg-canvas"),
    ("--color-text-muted", "--color-bg-surface"),
    ("--color-text-muted", "--color-bg-elevated"),
    ("--color-accent-neon", "--color-bg-canvas"),
    ("--color-accent-neon", "--color-bg-surface"),
    ("--color-accent-neon", "--color-bg-elevated"),
    ("--color-accent-neon", "--color-bg-inset"),
    ("--color-text-inverse", "--color-accent-neon"),
    ("--color-text-inverse", "--color-accent-neon-strong"),
    ("--color-danger", "--color-bg-surface"),
    ("--color-danger", "--color-danger-bg"),
    ("--color-warning", "--color-bg-surface"),
    ("--color-warning", "--color-warning-bg"),
    ("--color-success", "--color-bg-surface"),
    ("--color-success", "--color-success-bg"),
];

const COLOR_FUNCTIONS: [&str; 9] = [
    "rgb(", "rgba(", "hsl(", "hsla(", "oklch(", "oklab(", "hwb(", "lab(", "lch(",
];

/// Verifies all admin UI design-system, accessibility, CSP, and documentation guardrails.
pub(crate) fn check_workspace(root: &Path, static_files: &[&str]) -> Result<(), String> {
    let mut violations = Vec::new();

    check_static_asset_parity(root, static_files, &mut violations);
    check_index_html(root, &mut violations);
    check_style_css(root, &mut violations);
    check_admin_ui_rust(root, &mut violations);
    check_backend_csp(root, &mut violations);
    check_normative_docs(root, &mut violations);

    if violations.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "admin UI guardrail check failed with {} violation(s):\n- {}",
            violations.len(),
            violations.join("\n- ")
        ))
    }
}

fn read_workspace_file(
    root: &Path,
    rel_path: &str,
    violations: &mut Vec<String>,
) -> Option<String> {
    let full_path = root.join(rel_path);
    match fs::read_to_string(&full_path) {
        Ok(contents) => Some(contents),
        Err(error) => {
            violations.push(format!("failed to read {rel_path}: {error}"));
            None
        }
    }
}

fn check_static_asset_parity(root: &Path, static_files: &[&str], violations: &mut Vec<String>) {
    let static_dir_rel = "crates/admin-ui/static";
    let static_dir = root.join(static_dir_rel);

    let entries = match fs::read_dir(&static_dir) {
        Ok(entries) => entries,
        Err(error) => {
            violations.push(format!("failed to read {static_dir_rel}: {error}"));
            return;
        }
    };

    let mut actual_files = BTreeSet::new();
    for entry_result in entries {
        match entry_result {
            Ok(entry) => {
                let path = entry.path();
                if path.is_file() {
                    if let Some(name) = entry.file_name().to_str() {
                        actual_files.insert(name.to_owned());
                    } else {
                        violations.push(format!(
                            "non-UTF-8 filename in {static_dir_rel}: {:?}",
                            entry.file_name()
                        ));
                    }
                }
            }
            Err(error) => {
                violations.push(format!("failed to read entry in {static_dir_rel}: {error}"));
            }
        }
    }

    let expected_files: BTreeSet<&str> = static_files.iter().copied().collect();

    for expected in static_files {
        if !actual_files.contains(*expected) {
            violations.push(format!(
                "UI_STATIC_FILES lists '{expected}', which is missing from {static_dir_rel}/"
            ));
        }
    }

    for actual in &actual_files {
        if !expected_files.contains(actual.as_str()) {
            violations.push(format!(
                "{static_dir_rel}/{actual} exists on disk but is missing from UI_STATIC_FILES"
            ));
        }
    }
}

fn check_index_html(root: &Path, violations: &mut Vec<String>) {
    let Some(html) = read_workspace_file(root, "crates/admin-ui/static/index.html", violations)
    else {
        return;
    };
    let lower = html.to_ascii_lowercase();

    for required in [
        "<meta charset=\"utf-8\">",
        "<meta name=\"viewport\"",
        "lang=",
    ] {
        if !lower.contains(required) {
            violations.push(format!(
                "crates/admin-ui/static/index.html is missing required marker '{required}'"
            ));
        }
    }

    for forbidden in ["<style", "style=", "http://", "https://"] {
        if lower.contains(forbidden) {
            violations.push(format!(
                "crates/admin-ui/static/index.html contains forbidden pattern '{forbidden}'"
            ));
        }
    }
}

fn check_style_css(root: &Path, violations: &mut Vec<String>) {
    let Some(raw_css) = read_workspace_file(root, "crates/admin-ui/static/style.css", violations)
    else {
        return;
    };
    let css = strip_css_comments(&raw_css);

    if !css.contains("@layer") {
        violations.push("crates/admin-ui/static/style.css must declare CSS @layer".to_owned());
    }

    match extract_at_layer_tokens(&css) {
        Some((tokens_start, tokens_end)) => {
            let tokens_block = &css[tokens_start..tokens_end];
            let outside_tokens = format!("{}{}", &css[..tokens_start], &css[tokens_end..]);

            check_hardcoded_colors_outside_tokens(&outside_tokens, violations);
            check_wcag_contrast(tokens_block, violations);
        }
        None => {
            violations.push(
                "crates/admin-ui/static/style.css is missing a balanced '@layer tokens { ... }' block"
                    .to_owned(),
            );
        }
    }

    if !css.contains(":focus-visible") {
        violations.push(
            "crates/admin-ui/static/style.css must define ':focus-visible' styles".to_owned(),
        );
    }

    if !css.contains("prefers-reduced-motion") {
        violations.push(
            "crates/admin-ui/static/style.css must support 'prefers-reduced-motion'".to_owned(),
        );
    }

    if !has_media_feature(&css, "min-width") {
        violations.push(
            "crates/admin-ui/static/style.css must contain at least one mobile-first '@media (min-width:' rule"
                .to_owned(),
        );
    }

    if has_media_feature(&css, "max-width") {
        violations.push(
            "crates/admin-ui/static/style.css must not use '@media (max-width:'; use mobile-first min-width queries"
                .to_owned(),
        );
    }
}

fn push_next_char(input: &str, i: usize, out: &mut String) -> usize {
    let b = input.as_bytes()[i];
    if b.is_ascii() {
        out.push(b as char);
        i + 1
    } else if let Some(ch) = input[i..].chars().next() {
        out.push(ch);
        i + ch.len_utf8()
    } else {
        input.len()
    }
}

fn strip_css_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            i = push_next_char(input, i, &mut out);
            if b == b'\\' && i < bytes.len() {
                i = push_next_char(input, i, &mut out);
            } else if b == q {
                in_quote = None;
            }
            continue;
        }

        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }

        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                i = bytes.len();
            }
            continue;
        }

        i = push_next_char(input, i, &mut out);
    }

    out
}

fn has_media_feature(css: &str, feature: &str) -> bool {
    let lower = css.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;

    while let Some(rel) = lower[i..].find("@media") {
        let after_at = i + rel + "@media".len();
        let is_boundary = bytes
            .get(after_at)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'(');
        if !is_boundary {
            i = after_at;
            continue;
        }

        let prelude_end = lower[after_at..]
            .find(['{', ';'])
            .map_or(lower.len(), |offset| after_at + offset);
        let prelude = &lower[after_at..prelude_end];

        if prelude_contains_feature(prelude, feature) {
            return true;
        }

        i = prelude_end;
    }

    false
}

fn prelude_contains_feature(prelude: &str, feature: &str) -> bool {
    let mut search_from = 0;
    while let Some(rel_paren) = prelude[search_from..].find('(') {
        let after_paren = &prelude[search_from + rel_paren + 1..];
        let trimmed = after_paren.trim_start();
        if let Some(after_feat) = trimmed.strip_prefix(feature)
            && after_feat.trim_start().starts_with(':')
        {
            return true;
        }
        search_from += rel_paren + 1;
    }
    false
}

/// Returns the byte range `(start, end)` covering `@layer tokens { ... }` in `css`.
fn extract_at_layer_tokens(css: &str) -> Option<(usize, usize)> {
    let mut search_from = 0;
    while let Some(rel_idx) = css[search_from..].find("@layer") {
        let start = search_from + rel_idx;
        let after_at_layer = &css[start + "@layer".len()..];
        let trimmed = after_at_layer.trim_start();
        if let Some(after_tokens) = trimmed.strip_prefix("tokens") {
            let ws_len = after_at_layer.len() - trimmed.len();
            let after_tokens_trimmed = after_tokens.trim_start();
            if after_tokens_trimmed.starts_with('{') {
                let brace_offset = start
                    + "@layer".len()
                    + ws_len
                    + "tokens".len()
                    + (after_tokens.len() - after_tokens_trimmed.len());
                let end = find_matching_brace(css, brace_offset)?;
                return Some((start, end + 1));
            }
        }
        search_from = start + "@layer".len();
    }
    None
}

fn find_matching_brace(text: &str, open_brace_idx: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(open_brace_idx).copied() != Some(b'{') {
        return None;
    }

    let mut depth = 0usize;
    let mut i = open_brace_idx;
    let mut in_quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }

        match b {
            b'"' | b'\'' => in_quote = Some(b),
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }

    None
}

fn check_hardcoded_colors_outside_tokens(outside_tokens: &str, violations: &mut Vec<String>) {
    // Scan only CSS property declaration values (segments ending in `;` or `}` that contain `:`).
    // Segments ending in `{` are selectors or at-rule headers (e.g. `#app:hover {`), avoiding
    // false positives on ID selectors.
    let bytes = outside_tokens.as_bytes();
    let mut seg_start = 0usize;
    let mut i = 0usize;
    let mut in_quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }

        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            i += 1;
            continue;
        }

        if b == b'{' {
            seg_start = i + 1;
        } else if b == b';' || b == b'}' {
            let segment = &outside_tokens[seg_start..i];
            if let Some(colon_idx) = segment.find(':') {
                let prop = segment[..colon_idx].trim();
                let value = segment[colon_idx + 1..].trim();
                if !prop.is_empty() && !value.is_empty() {
                    if let Some(hex) = find_hex_color_literal(value) {
                        violations.push(format!(
                            "crates/admin-ui/static/style.css uses hardcoded hex color '{hex}' in '{prop}' outside @layer tokens"
                        ));
                    }
                    let lower_val = value.to_ascii_lowercase();
                    for func in COLOR_FUNCTIONS {
                        if lower_val.contains(func) {
                            violations.push(format!(
                                "crates/admin-ui/static/style.css uses hardcoded color function '{func}...)' in '{prop}' outside @layer tokens"
                            ));
                        }
                    }
                }
            }
            seg_start = i + 1;
        }

        i += 1;
    }
}

fn find_hex_color_literal(value: &str) -> Option<&str> {
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let hex_start = i + 1;
            let mut hex_end = hex_start;
            while hex_end < bytes.len() && bytes[hex_end].is_ascii_hexdigit() {
                hex_end += 1;
            }
            let hex_len = hex_end - hex_start;
            let valid_boundary = hex_end == bytes.len()
                || !(bytes[hex_end].is_ascii_alphanumeric()
                    || bytes[hex_end] == b'_'
                    || bytes[hex_end] == b'-');
            if matches!(hex_len, 3 | 4 | 6 | 8) && valid_boundary {
                return Some(&value[i..hex_end]);
            }
            i = hex_end;
        } else {
            i += 1;
        }
    }
    None
}

fn check_wcag_contrast(tokens_block: &str, violations: &mut Vec<String>) {
    let colors = parse_color_tokens(tokens_block);

    for (fg_name, bg_name) in REQUIRED_CONTRAST_PAIRS {
        let Some(fg_rgb) = colors.get(fg_name) else {
            violations.push(format!(
                "crates/admin-ui/static/style.css @layer tokens is missing hex color token '{fg_name}'"
            ));
            continue;
        };
        let Some(bg_rgb) = colors.get(bg_name) else {
            violations.push(format!(
                "crates/admin-ui/static/style.css @layer tokens is missing hex color token '{bg_name}'"
            ));
            continue;
        };

        let ratio = contrast_ratio(*fg_rgb, *bg_rgb);
        if ratio < 4.5 {
            violations.push(format!(
                "WCAG AA contrast violation: '{fg_name}' on '{bg_name}' has ratio {ratio:.2}:1 (< 4.50:1)"
            ));
        }
    }
}

fn parse_color_tokens(tokens_block: &str) -> BTreeMap<String, (u8, u8, u8)> {
    let mut map = BTreeMap::new();
    for segment in tokens_block.split([';', '{', '}']) {
        let Some(colon_idx) = segment.find(':') else {
            continue;
        };
        let name = segment[..colon_idx].trim();
        let value = segment[colon_idx + 1..].trim();
        if name.starts_with("--color-")
            && let Some(rgb) = parse_hex_rrggbb(value)
        {
            map.insert(name.to_owned(), rgb);
        }
    }
    map
}

fn parse_hex_rrggbb(value: &str) -> Option<(u8, u8, u8)> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

fn relative_luminance((r, g, b): (u8, u8, u8)) -> f64 {
    fn channel(c: u8) -> f64 {
        let v = f64::from(c) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }

    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

fn contrast_ratio(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (l1, l2) = if la >= lb { (la, lb) } else { (lb, la) };
    (l1 + 0.05) / (l2 + 0.05)
}

fn check_admin_ui_rust(root: &Path, violations: &mut Vec<String>) {
    let Some(source) = read_workspace_file(root, "crates/admin-ui/src/lib.rs", violations) else {
        return;
    };

    let prod_code = match source.find("#[cfg(test)]") {
        Some(idx) => &source[..idx],
        None => &source,
    };

    for forbidden in [
        "set_inner_html",
        "inner_html",
        "set_attribute(\"style\"",
        ".style()",
        "http://",
        "https://",
    ] {
        if prod_code.contains(forbidden) {
            violations.push(format!(
                "crates/admin-ui/src/lib.rs non-test code contains forbidden pattern '{forbidden}'"
            ));
        }
    }

    for required in ["data-label", "role", "aria-live"] {
        if !prod_code.contains(required) {
            violations.push(format!(
                "crates/admin-ui/src/lib.rs non-test code is missing required accessibility/responsive marker '{required}'"
            ));
        }
    }
}

fn check_backend_csp(root: &Path, violations: &mut Vec<String>) {
    let Some(source) = read_workspace_file(root, "crates/admin-api/src/assets.rs", violations)
    else {
        return;
    };

    let csp_section = match extract_csp_constant(&source) {
        Some(value) => value,
        None => {
            violations.push(
                "crates/admin-api/src/assets.rs is missing CONTENT_SECURITY_POLICY_VALUE"
                    .to_owned(),
            );
            return;
        }
    };

    for required in [
        "default-src 'self'",
        "style-src 'self'",
        "frame-ancestors 'none'",
    ] {
        if !csp_section.contains(required) {
            violations.push(format!(
                "crates/admin-api/src/assets.rs CONTENT_SECURITY_POLICY_VALUE is missing '{required}'"
            ));
        }
    }

    if csp_section.contains("'unsafe-inline'") {
        violations.push(
            "crates/admin-api/src/assets.rs CONTENT_SECURITY_POLICY_VALUE must not allow 'unsafe-inline'"
                .to_owned(),
        );
    }
}

fn extract_csp_constant(source: &str) -> Option<&str> {
    let marker = "CONTENT_SECURITY_POLICY_VALUE";
    let start = source.find(marker)?;
    let rest = &source[start..];
    let eq_idx = rest.find('=')?;
    let after_eq = &rest[eq_idx + 1..];
    let open_quote = after_eq.find('"')?;
    let content = &after_eq[open_quote + 1..];
    let close_quote = content.find('"')?;
    Some(&content[..close_quote])
}

fn check_normative_docs(root: &Path, violations: &mut Vec<String>) {
    if !root.join("docs/DESIGN_SYSTEM.md").is_file() {
        violations.push("docs/DESIGN_SYSTEM.md does not exist".to_owned());
    }

    let Some(agents_md) = read_workspace_file(root, "AGENTS.md", violations) else {
        return;
    };

    if !agents_md.contains("docs/DESIGN_SYSTEM.md") {
        violations.push("AGENTS.md must reference 'docs/DESIGN_SYSTEM.md'".to_owned());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    const STATIC_FILES: [&str; 4] = ["index.html", "bootstrap.js", "style.css", "favicon.svg"];

    struct TempWorkspace {
        path: std::path::PathBuf,
    }

    impl TempWorkspace {
        fn new(label: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock after epoch")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "scomp-xtask-ui-guard-{label}-{}-{unique}",
                std::process::id()
            ));
            fs::create_dir_all(path.join("crates/admin-ui/static")).unwrap();
            fs::create_dir_all(path.join("crates/admin-ui/src")).unwrap();
            fs::create_dir_all(path.join("crates/admin-api/src")).unwrap();
            fs::create_dir_all(path.join("docs")).unwrap();
            Self { path }
        }

        fn write(&self, rel: &str, contents: &str) {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(full, contents).unwrap();
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn seed_valid_workspace(ws: &TempWorkspace) {
        ws.write(
            "crates/admin-ui/static/index.html",
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"></head><body><div id=\"app\"></div></body></html>",
        );
        ws.write("crates/admin-ui/static/bootstrap.js", "// wasm bootstrap");
        ws.write(
            "crates/admin-ui/static/favicon.svg",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
        );
        ws.write(
            "crates/admin-ui/static/style.css",
            r"
@layer reset, tokens, base;
@layer tokens {
  :root {
    --color-bg-canvas: #050807;
    --color-bg-surface: #0b110f;
    --color-bg-elevated: #111a17;
    --color-bg-inset: #070c0a;
    --color-text-primary: #e8f5ee;
    --color-text-secondary: #9bb8a9;
    --color-text-muted: #769485;
    --color-text-inverse: #040a07;
    --color-accent-neon: #39ff88;
    --color-accent-neon-strong: #6bffa6;
    --color-danger: #ff6b7a;
    --color-danger-bg: #1f0d11;
    --color-warning: #f5c451;
    --color-warning-bg: #1c1608;
    --color-success: #39ff88;
    --color-success-bg: #081c11;
  }
}
@layer base {
  #app { color: var(--color-text-primary); }
  :focus-visible { outline: 2px solid var(--color-accent-neon); }
  @media (prefers-reduced-motion: reduce) { * { transition: none; } }
  @media (min-width: 48rem) { .grid { display: grid; } }
}
",
        );
        ws.write(
            "crates/admin-ui/src/lib.rs",
            r#"
pub fn render() {
    let _ = ("data-label", "role", "aria-live");
}
"#,
        );
        ws.write(
            "crates/admin-api/src/assets.rs",
            "const CONTENT_SECURITY_POLICY_VALUE: &str = \"default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; frame-ancestors 'none'\";",
        );
        ws.write("docs/DESIGN_SYSTEM.md", "# Design System\n");
        ws.write("AGENTS.md", "See docs/DESIGN_SYSTEM.md.\n");
    }

    #[test]
    fn workspace_passes_ui_guardrails() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("workspace root");
        if let Err(err) = check_workspace(&root, &STATIC_FILES) {
            panic!("expected workspace to pass UI guardrails, got:\n{err}");
        }
    }

    #[test]
    fn rejects_hardcoded_hex_color_outside_tokens() {
        let ws = TempWorkspace::new("hex");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            r"
@layer tokens {
  :root {
    --color-bg-canvas: #050807;
    --color-bg-surface: #0b110f;
    --color-bg-elevated: #111a17;
    --color-bg-inset: #070c0a;
    --color-text-primary: #e8f5ee;
    --color-text-secondary: #9bb8a9;
    --color-text-muted: #769485;
    --color-text-inverse: #040a07;
    --color-accent-neon: #39ff88;
    --color-accent-neon-strong: #6bffa6;
    --color-danger: #ff6b7a;
    --color-danger-bg: #1f0d11;
    --color-warning: #f5c451;
    --color-warning-bg: #1c1608;
    --color-success: #39ff88;
    --color-success-bg: #081c11;
  }
}
@layer base {
  .bad { color: #ff00aa; }
  :focus-visible { outline: 2px solid var(--color-accent-neon); }
  @media (prefers-reduced-motion: reduce) { * { transition: none; } }
  @media (min-width: 48rem) { .grid { display: grid; } }
}
",
        );

        let err = check_workspace(&ws.path, &STATIC_FILES).unwrap_err();
        assert!(err.contains("#ff00aa"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_low_contrast_token_pair() {
        let ws = TempWorkspace::new("contrast");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            r"
@layer tokens {
  :root {
    --color-bg-canvas: #050807;
    --color-bg-surface: #0b110f;
    --color-bg-elevated: #111a17;
    --color-bg-inset: #070c0a;
    --color-text-primary: #e8f5ee;
    --color-text-secondary: #9bb8a9;
    --color-text-muted: #222222;
    --color-text-inverse: #040a07;
    --color-accent-neon: #39ff88;
    --color-accent-neon-strong: #6bffa6;
    --color-danger: #ff6b7a;
    --color-danger-bg: #1f0d11;
    --color-warning: #f5c451;
    --color-warning-bg: #1c1608;
    --color-success: #39ff88;
    --color-success-bg: #081c11;
  }
}
@layer base {
  :focus-visible { outline: 2px solid var(--color-accent-neon); }
  @media (prefers-reduced-motion: reduce) { * { transition: none; } }
  @media (min-width: 48rem) { .grid { display: grid; } }
}
",
        );

        let err = check_workspace(&ws.path, &STATIC_FILES).unwrap_err();
        assert!(
            err.contains("WCAG AA contrast violation"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_missing_focus_visible() {
        let ws = TempWorkspace::new("focus");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            r"
@layer tokens {
  :root {
    --color-bg-canvas: #050807;
    --color-bg-surface: #0b110f;
    --color-bg-elevated: #111a17;
    --color-bg-inset: #070c0a;
    --color-text-primary: #e8f5ee;
    --color-text-secondary: #9bb8a9;
    --color-text-muted: #769485;
    --color-text-inverse: #040a07;
    --color-accent-neon: #39ff88;
    --color-accent-neon-strong: #6bffa6;
    --color-danger: #ff6b7a;
    --color-danger-bg: #1f0d11;
    --color-warning: #f5c451;
    --color-warning-bg: #1c1608;
    --color-success: #39ff88;
    --color-success-bg: #081c11;
  }
}
@layer base {
  @media (prefers-reduced-motion: reduce) { * { transition: none; } }
  @media (min-width: 48rem) { .grid { display: grid; } }
}
",
        );

        let err = check_workspace(&ws.path, &STATIC_FILES).unwrap_err();
        assert!(err.contains(":focus-visible"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_max_width_media_query() {
        let ws = TempWorkspace::new("maxwidth");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            r"
@layer tokens {
  :root {
    --color-bg-canvas: #050807;
    --color-bg-surface: #0b110f;
    --color-bg-elevated: #111a17;
    --color-bg-inset: #070c0a;
    --color-text-primary: #e8f5ee;
    --color-text-secondary: #9bb8a9;
    --color-text-muted: #769485;
    --color-text-inverse: #040a07;
    --color-accent-neon: #39ff88;
    --color-accent-neon-strong: #6bffa6;
    --color-danger: #ff6b7a;
    --color-danger-bg: #1f0d11;
    --color-warning: #f5c451;
    --color-warning-bg: #1c1608;
    --color-success: #39ff88;
    --color-success-bg: #081c11;
  }
}
@layer base {
  :focus-visible { outline: 2px solid var(--color-accent-neon); }
  @media (prefers-reduced-motion: reduce) { * { transition: none; } }
  @media (min-width: 48rem) { .grid { display: grid; } }
  @media (max-width: 40rem) { .grid { display: block; } }
}
",
        );

        let err = check_workspace(&ws.path, &STATIC_FILES).unwrap_err();
        assert!(err.contains("max-width"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_screen_and_padded_max_width_media_query() {
        let ws = TempWorkspace::new("maxwidth-screen");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            r"
@layer tokens {
  :root {
    --color-bg-canvas: #050807;
    --color-bg-surface: #0b110f;
    --color-bg-elevated: #111a17;
    --color-bg-inset: #070c0a;
    --color-text-primary: #e8f5ee;
    --color-text-secondary: #9bb8a9;
    --color-text-muted: #769485;
    --color-text-inverse: #040a07;
    --color-accent-neon: #39ff88;
    --color-accent-neon-strong: #6bffa6;
    --color-danger: #ff6b7a;
    --color-danger-bg: #1f0d11;
    --color-warning: #f5c451;
    --color-warning-bg: #1c1608;
    --color-success: #39ff88;
    --color-success-bg: #081c11;
  }
}
@layer base {
  :focus-visible { outline: 2px solid var(--color-accent-neon); }
  @media (prefers-reduced-motion: reduce) { * { transition: none; } }
  @media (min-width: 48rem) { .grid { display: grid; } }
  @media screen and (max-width: 40rem) { .grid { display: block; } }
  @media ( max-width : 30rem ) { .grid { display: none; } }
}
",
        );

        let err = check_workspace(&ws.path, &STATIC_FILES).unwrap_err();
        assert!(err.contains("max-width"), "unexpected error: {err}");
    }

    #[test]
    fn strip_css_comments_preserves_utf8_in_quotes() {
        let input = "a::before { content: \"✓ café \\€\"; /* comment */ }";
        let stripped = strip_css_comments(input);
        assert_eq!(stripped, "a::before { content: \"✓ café \\€\";  }");
    }

    #[test]
    fn rejects_inline_style_in_html() {
        let ws = TempWorkspace::new("html");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/index.html",
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"></head><body><div id=\"app\" style=\"color:red\"></div></body></html>",
        );

        let err = check_workspace(&ws.path, &STATIC_FILES).unwrap_err();
        assert!(err.contains("style="), "unexpected error: {err}");
    }

    #[test]
    fn rejects_forbidden_dom_apis_in_rust() {
        let ws = TempWorkspace::new("rust");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/src/lib.rs",
            r#"
pub fn render(el: &Element) {
    el.set_inner_html("<b>hi</b>");
    el.set_attribute("style", "color:red");
    let _ = ("data-label", "role", "aria-live");
}
"#,
        );

        let err = check_workspace(&ws.path, &STATIC_FILES).unwrap_err();
        assert!(err.contains("set_inner_html"), "unexpected error: {err}");
        assert!(
            err.contains("set_attribute(\"style\""),
            "unexpected error: {err}"
        );
    }
}
