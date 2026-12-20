//! CSS lexical scanning, token isolation, and WCAG 2.1 AA contrast guardrails.

use std::collections::BTreeMap;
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

/// Verifies CSS `@layer` structure, token-only color rules, WCAG contrast, and responsive queries.
pub(super) fn check_style_css(root: &Path, violations: &mut Vec<String>) {
    let Some(raw_css) =
        super::read_workspace_file(root, "crates/admin-ui/static/style.css", violations)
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

    check_field_help_touch_target(&css, violations);
}

fn find_field_help_toggle_rule(css: &str) -> Result<Option<(usize, usize)>, &'static str> {
    const SELECTOR: &str = ".field-help-toggle";
    let bytes = css.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if bytes[i..].starts_with(SELECTOR.as_bytes()) {
            let prev_ok = i == 0
                || !matches!(
                    bytes[i - 1],
                    b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_'
                );
            let after = i + SELECTOR.len();
            let next_ok = bytes
                .get(after)
                .is_some_and(|ch| ch.is_ascii_whitespace() || *ch == b',' || *ch == b'{');
            if prev_ok && next_ok {
                let Some(open) = css[after..].find('{').map(|offset| after + offset) else {
                    return Err(
                        "crates/admin-ui/static/style.css has an invalid .field-help-toggle rule",
                    );
                };
                let Some(end) = find_matching_brace(css, open) else {
                    return Err(
                        "crates/admin-ui/static/style.css has an unbalanced .field-help-toggle rule",
                    );
                };
                return Ok(Some((open, end)));
            }
            i = after;
            continue;
        }
        i += 1;
    }

    Ok(None)
}

fn check_field_help_touch_target(css: &str, violations: &mut Vec<String>) {
    let (open, end) = match find_field_help_toggle_rule(css) {
        Ok(Some(range)) => range,
        Ok(None) => {
            violations
                .push("crates/admin-ui/static/style.css is missing .field-help-toggle".to_owned());
            return;
        }
        Err(message) => {
            violations.push(message.to_owned());
            return;
        }
    };
    let rule = &css[open + 1..end];
    let mut declarations = BTreeMap::new();
    for segment in rule.split(';') {
        if let Some((prop, value)) = segment.split_once(':') {
            declarations.insert(prop.trim(), value.trim());
        }
    }
    for property in ["min-width", "min-height"] {
        if declarations.get(property) != Some(&"44px") {
            violations.push(format!(
                "crates/admin-ui/static/style.css .field-help-toggle must define {property}: 44px"
            ));
        }
    }
}

/// Scans past a quoted literal starting at `start` (`"` or `'`), honoring `\` escapes.
pub(super) fn skip_quoted(bytes: &[u8], start: usize) -> usize {
    let Some(&quote) = bytes.get(start) else {
        return bytes.len();
    };
    let mut i = start + 1;
    while let Some(&b) = bytes.get(i) {
        if b == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        i += 1;
        if b == quote {
            return i;
        }
    }
    bytes.len()
}

fn strip_css_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut copy_from = 0;
    let mut i = 0;

    while let Some(&b) = bytes.get(i) {
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }

        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            out.push_str(&input[copy_from..i]);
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
            copy_from = i;
            continue;
        }

        i += 1;
    }

    if copy_from < input.len() {
        out.push_str(&input[copy_from..]);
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

    while let Some(&b) = bytes.get(i) {
        match b {
            b'"' | b'\'' => {
                i = skip_quoted(bytes, i);
                continue;
            }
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

    while let Some(&b) = bytes.get(i) {
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_css_comments_preserves_utf8_in_quotes() {
        let input = "a::before { content: \"✓ café \\€\"; /* comment */ }";
        let stripped = strip_css_comments(input);
        assert_eq!(stripped, "a::before { content: \"✓ café \\€\";  }");
    }

    #[test]
    fn strip_css_comments_ignores_comment_markers_in_quotes_and_preserves_newlines() {
        let input = "a { content: \"/* keep */\"; }\n/* drop\nline */\nb { color: var(--c); }";
        let stripped = strip_css_comments(input);
        assert_eq!(
            stripped,
            "a { content: \"/* keep */\"; }\n\n\nb { color: var(--c); }"
        );
    }

    #[test]
    fn skip_quoted_handles_escaped_quotes_and_unclosed_literals() {
        assert_eq!(skip_quoted(b"\"a\\\"b\" rest", 0), 6);
        assert_eq!(skip_quoted(b"'a\\\\' rest", 0), 5);
        assert_eq!(skip_quoted(b"\"unclosed\\", 0), 10);
    }

    #[test]
    fn find_matching_brace_ignores_braces_in_quotes() {
        let css = "{ content: \"}\"; .inner { color: var(--a); } }";
        assert_eq!(find_matching_brace(css, 0), Some(css.len() - 1));
    }

    #[test]
    fn check_field_help_touch_target_accepts_whitespace_variations() {
        let mut violations = Vec::new();
        check_field_help_touch_target(
            ".field-help-toggle { min-width:44px; min-height : 44px; }",
            &mut violations,
        );
        assert!(violations.is_empty(), "unexpected: {violations:?}");
    }

    #[test]
    fn check_field_help_touch_target_skips_pseudo_prefix_and_quoted_matches() {
        let mut violations = Vec::new();
        let css = r#"
            .note::before { content: ".field-help-toggle { }"; }
            .field-help-toggle-icon { width: 12px; }
            .field-help-toggle:hover { color: var(--c); }
            .field-help-toggle { min-width: 44px; min-height: 44px; }
        "#;
        check_field_help_touch_target(css, &mut violations);
        assert!(violations.is_empty(), "unexpected: {violations:?}");
    }

    #[test]
    fn check_field_help_touch_target_reports_missing_rule() {
        let mut violations = Vec::new();
        let css = ".field-help-toggle:hover { min-width: 44px; min-height: 44px; }";
        check_field_help_touch_target(css, &mut violations);
        assert_eq!(
            violations,
            vec!["crates/admin-ui/static/style.css is missing .field-help-toggle"]
        );
    }

    #[test]
    fn check_field_help_touch_target_handles_multibyte_utf8_outside_quotes() {
        let mut violations = Vec::new();
        let css =
            ".café { color: var(--c); } .field-help-toggle { min-width: 44px; min-height: 44px; }";
        check_field_help_touch_target(css, &mut violations);
        assert!(violations.is_empty(), "unexpected: {violations:?}");
    }
}
