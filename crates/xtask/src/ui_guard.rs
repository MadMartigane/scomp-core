//! Pure-Rust anti-drift guardrails for the admin UI, design tokens, CSP, and docs.

mod css;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Verifies all admin UI design-system, accessibility, CSP, and documentation guardrails.
pub(crate) fn check_workspace(root: &Path, static_files: &[&str]) -> Result<(), String> {
    let mut violations = Vec::new();

    check_static_asset_parity(root, static_files, &mut violations);
    check_index_html(root, &mut violations);
    css::check_style_css(root, &mut violations);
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

fn match_const_csp_decl(source: &str, i: usize) -> Option<&str> {
    let bytes = source.as_bytes();
    if bytes.get(i).copied() != Some(b'c') {
        return None;
    }

    let prev_is_ident = i > 0
        && bytes.get(i - 1).is_some_and(|&prev| {
            if prev.is_ascii() {
                prev.is_ascii_alphanumeric() || prev == b'_'
            } else {
                source[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            }
        });
    if prev_is_ident {
        return None;
    }

    let after_const = source[i..].strip_prefix("const")?;
    if !after_const
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_whitespace)
    {
        return None;
    }

    let after_name = after_const
        .trim_start()
        .strip_prefix("CONTENT_SECURITY_POLICY_VALUE")?;
    let next_is_ident = after_name
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_');
    if next_is_ident {
        return None;
    }

    Some(after_name)
}

fn extract_csp_constant(source: &str) -> Option<&str> {
    let bytes = source.as_bytes();
    let mut i = 0;
    let mut block_depth = 0usize;

    while let Some(&b) = bytes.get(i) {
        if block_depth > 0 {
            if bytes.get(i..i + 2) == Some(b"/*") {
                block_depth += 1;
                i += 2;
            } else if bytes.get(i..i + 2) == Some(b"*/") {
                block_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        if bytes.get(i..i + 2) == Some(b"//") {
            while bytes.get(i).is_some_and(|&byte| byte != b'\n') {
                i += 1;
            }
            continue;
        }

        if bytes.get(i..i + 2) == Some(b"/*") {
            block_depth = 1;
            i += 2;
            continue;
        }

        if b == b'\'' {
            if bytes.get(i + 1) == Some(&b'\\') {
                if let Some(rest) = bytes.get(i + 3..)
                    && let Some(rel_end) = rest.iter().take(12).position(|&byte| byte == b'\'')
                {
                    i += 3 + rel_end + 1;
                    continue;
                }
            } else if let Some(ch) = source[i + 1..].chars().next()
                && ch != '\''
                && ch != '\n'
                && bytes.get(i + 1 + ch.len_utf8()) == Some(&b'\'')
            {
                i += 1 + ch.len_utf8() + 1;
                continue;
            }
            i += 1;
            continue;
        }

        if b == b'"' {
            i = css::skip_quoted(bytes, i);
            continue;
        }

        if let Some(after_name) = match_const_csp_decl(source, i)
            && let Some(eq_idx) = after_name.find('=')
        {
            let after_eq = after_name[eq_idx + 1..].trim_start();
            if after_eq.starts_with('"') {
                let end = css::skip_quoted(after_eq.as_bytes(), 0);
                if end >= 2 && after_eq.as_bytes().get(end - 1) == Some(&b'"') {
                    return Some(&after_eq[1..end - 1]);
                }
            }
        }

        i += 1;
    }

    None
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

    const VALID_TOKENS_CSS: &str = r"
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
";

    const VALID_BASE_RULES: &str = r"
  #app { color: var(--color-text-primary); }
  .field-help-toggle { min-width: 44px; min-height: 44px; }
  :focus-visible { outline: 2px solid var(--color-accent-neon); }
  @media (prefers-reduced-motion: reduce) { * { transition: none; } }
  @media (min-width: 48rem) { .grid { display: grid; } }
";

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

    fn style_css_with_tokens(tokens: &str, body: &str) -> String {
        format!(
            "@layer reset, tokens, base;\n@layer tokens {{\n  :root {{\n{tokens}\n  }}\n}}\n{body}\n"
        )
    }

    fn style_css(body: &str) -> String {
        style_css_with_tokens(VALID_TOKENS_CSS, body)
    }

    fn valid_base_css(extra_rules: &str) -> String {
        format!("@layer base {{\n{VALID_BASE_RULES}\n{extra_rules}\n}}")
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
            &style_css(&valid_base_css("")),
        );
        for file in crate::UI_STATIC_FILES {
            let rel = format!("crates/admin-ui/static/{file}");
            if !ws.path.join(&rel).exists() {
                ws.write(&rel, "");
            }
        }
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
        if let Err(err) = check_workspace(&root, &crate::UI_STATIC_FILES) {
            panic!("expected workspace to pass UI guardrails, got:\n{err}");
        }
    }

    #[test]
    fn rejects_small_field_help_touch_target() {
        let ws = TempWorkspace::new("small-help-target");
        seed_valid_workspace(&ws);
        let css = style_css(&valid_base_css(""))
            .replacen("min-width: 44px", "min-width: 24px", 1)
            .replacen("min-height: 44px", "min-height: 24px", 1);
        ws.write("crates/admin-ui/static/style.css", &css);

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains(".field-help-toggle must define min-width: 44px")
                && err.contains(".field-help-toggle must define min-height: 44px"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_missing_static_asset() {
        let ws = TempWorkspace::new("missing-asset");
        seed_valid_workspace(&ws);
        fs::remove_file(ws.path.join("crates/admin-ui/static/favicon.svg")).unwrap();

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("missing from crates/admin-ui/static/"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_unexpected_extra_static_asset() {
        let ws = TempWorkspace::new("extra-asset");
        seed_valid_workspace(&ws);
        ws.write("crates/admin-ui/static/extra.txt", "unexpected");

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("exists on disk but is missing from UI_STATIC_FILES"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_hardcoded_hex_color_outside_tokens() {
        let ws = TempWorkspace::new("hex");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            &style_css(&valid_base_css("  .bad { color: #ff00aa; }")),
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(err.contains("#ff00aa"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_color_functions_outside_tokens() {
        let ws = TempWorkspace::new("color-fn");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            &style_css(&valid_base_css(
                "  .bad-rgb { color: rgb(255, 0, 0); }\n  .bad-rgba { border-color: rgba(0, 0, 0, 0.5); }\n  .bad-oklch { background: oklch(0.7 0.2 140); }",
            )),
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(err.contains("rgb(...)"), "unexpected error: {err}");
        assert!(err.contains("rgba(...)"), "unexpected error: {err}");
        assert!(err.contains("oklch(...)"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_low_contrast_token_pair() {
        let ws = TempWorkspace::new("contrast");
        seed_valid_workspace(&ws);
        let low_contrast_tokens = VALID_TOKENS_CSS.replace("#769485", "#222222");
        ws.write(
            "crates/admin-ui/static/style.css",
            &style_css_with_tokens(&low_contrast_tokens, &valid_base_css("")),
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("WCAG AA contrast violation"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_missing_at_layer() {
        let ws = TempWorkspace::new("missing-layer");
        seed_valid_workspace(&ws);
        ws.write("crates/admin-ui/static/style.css", VALID_BASE_RULES);

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("must declare CSS @layer"),
            "unexpected error: {err}"
        );
        assert!(
            err.contains("missing a balanced '@layer tokens { ... }' block"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_missing_at_layer_tokens() {
        let ws = TempWorkspace::new("missing-layer-tokens");
        seed_valid_workspace(&ws);
        ws.write("crates/admin-ui/static/style.css", &valid_base_css(""));

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("missing a balanced '@layer tokens { ... }' block"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_missing_focus_visible() {
        let ws = TempWorkspace::new("focus");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            &style_css(
                "@layer base {\n  @media (prefers-reduced-motion: reduce) { * { transition: none; } }\n  @media (min-width: 48rem) { .grid { display: grid; } }\n}",
            ),
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(err.contains(":focus-visible"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_missing_prefers_reduced_motion() {
        let ws = TempWorkspace::new("reduced-motion");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            &style_css(
                "@layer base {\n  :focus-visible { outline: 2px solid var(--color-accent-neon); }\n  @media (min-width: 48rem) { .grid { display: grid; } }\n}",
            ),
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("prefers-reduced-motion"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_missing_min_width_media_query() {
        let ws = TempWorkspace::new("missing-min-width");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            &style_css(
                "@layer base {\n  :focus-visible { outline: 2px solid var(--color-accent-neon); }\n  @media (prefers-reduced-motion: reduce) { * { transition: none; } }\n}",
            ),
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(err.contains("min-width"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_max_width_media_query() {
        let ws = TempWorkspace::new("maxwidth");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            &style_css(&valid_base_css(
                "  @media (max-width: 40rem) { .grid { display: block; } }",
            )),
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(err.contains("max-width"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_screen_and_padded_max_width_media_query() {
        let ws = TempWorkspace::new("maxwidth-screen");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/style.css",
            &style_css(&valid_base_css(
                "  @media screen and (max-width: 40rem) { .grid { display: block; } }\n  @media ( max-width : 30rem ) { .grid { display: none; } }",
            )),
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(err.contains("max-width"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_inline_style_in_html() {
        let ws = TempWorkspace::new("html");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/index.html",
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"></head><body><div id=\"app\" style=\"color:red\"></div></body></html>",
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(err.contains("style="), "unexpected error: {err}");
    }

    #[test]
    fn rejects_missing_html_required_markers() {
        let ws = TempWorkspace::new("html-markers");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-ui/static/index.html",
            "<!doctype html><html><head></head><body><div id=\"app\"></div></body></html>",
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("<meta charset=\"utf-8\">"),
            "unexpected error: {err}"
        );
        assert!(
            err.contains("<meta name=\"viewport\""),
            "unexpected error: {err}"
        );
        assert!(err.contains("lang="), "unexpected error: {err}");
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
    let _ = el.inner_html();
    el.set_attribute("style", "color:red");
    let _ = el.style();
    let _ = ("http://example.com", "https://example.com");
    let _ = ("data-label", "role", "aria-live");
}
"#,
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(err.contains("set_inner_html"), "unexpected error: {err}");
        assert!(err.contains("inner_html"), "unexpected error: {err}");
        assert!(
            err.contains("set_attribute(\"style\""),
            "unexpected error: {err}"
        );
        assert!(err.contains(".style()"), "unexpected error: {err}");
        assert!(err.contains("http://"), "unexpected error: {err}");
        assert!(err.contains("https://"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_missing_rust_accessibility_markers() {
        let ws = TempWorkspace::new("rust-a11y");
        seed_valid_workspace(&ws);
        ws.write("crates/admin-ui/src/lib.rs", "pub fn render() {}\n");

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(err.contains("data-label"), "unexpected error: {err}");
        assert!(err.contains("role"), "unexpected error: {err}");
        assert!(err.contains("aria-live"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_missing_csp_constant() {
        let ws = TempWorkspace::new("csp-missing");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-api/src/assets.rs",
            "const OTHER: &str = \"x\";\n",
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("missing CONTENT_SECURITY_POLICY_VALUE"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_comment_only_csp_constant() {
        let ws = TempWorkspace::new("csp-comment-only");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-api/src/assets.rs",
            r#"
// const CONTENT_SECURITY_POLICY_VALUE: &str = "default-src 'self'; style-src 'self'; frame-ancestors 'none'";
/*
 * const CONTENT_SECURITY_POLICY_VALUE: &str = "default-src 'self'; style-src 'self'; frame-ancestors 'none'";
 */
"#,
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("missing CONTENT_SECURITY_POLICY_VALUE"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_invalid_csp_directives_and_unsafe_inline_even_after_valid_comment() {
        let ws = TempWorkspace::new("csp-directives");
        seed_valid_workspace(&ws);
        ws.write(
            "crates/admin-api/src/assets.rs",
            r#"
// Expected: CONTENT_SECURITY_POLICY_VALUE = "default-src 'self'; style-src 'self'; frame-ancestors 'none'"
/* const CONTENT_SECURITY_POLICY_VALUE: &str = "default-src 'self'; style-src 'self'; frame-ancestors 'none'"; */
const QUOTE: char = '"';
pub(crate) const CONTENT_SECURITY_POLICY_VALUE: &str = "script-src 'self' 'unsafe-inline'";
"#,
        );

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("default-src 'self'"),
            "unexpected error: {err}"
        );
        assert!(err.contains("style-src 'self'"), "unexpected error: {err}");
        assert!(
            err.contains("frame-ancestors 'none'"),
            "unexpected error: {err}"
        );
        assert!(err.contains("'unsafe-inline'"), "unexpected error: {err}");
    }

    #[test]
    fn extract_csp_constant_ignores_comments_before_valid_const() {
        let source = r#"
/// Docs mentioning CONTENT_SECURITY_POLICY_VALUE = "unsafe-inline"
/* const CONTENT_SECURITY_POLICY_VALUE: &str = "broken"; */
const MIMES: &str = "text/*";
const QUOTE: char = '"';
const CONTENT_SECURITY_POLICY_VALUE: &str = "default-src 'self'; style-src 'self'; frame-ancestors 'none'";
"#;
        assert_eq!(
            extract_csp_constant(source),
            Some("default-src 'self'; style-src 'self'; frame-ancestors 'none'")
        );
    }

    #[test]
    fn rejects_missing_design_system_doc() {
        let ws = TempWorkspace::new("missing-design-doc");
        seed_valid_workspace(&ws);
        fs::remove_file(ws.path.join("docs/DESIGN_SYSTEM.md")).unwrap();

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("docs/DESIGN_SYSTEM.md does not exist"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_missing_agents_md() {
        let ws = TempWorkspace::new("missing-agents");
        seed_valid_workspace(&ws);
        fs::remove_file(ws.path.join("AGENTS.md")).unwrap();

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("failed to read AGENTS.md"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_agents_md_without_design_system_reference() {
        let ws = TempWorkspace::new("agents-no-ref");
        seed_valid_workspace(&ws);
        ws.write("AGENTS.md", "# Repository Guidelines\n");

        let err = check_workspace(&ws.path, &crate::UI_STATIC_FILES).unwrap_err();
        assert!(
            err.contains("AGENTS.md must reference 'docs/DESIGN_SYSTEM.md'"),
            "unexpected error: {err}"
        );
    }
}
