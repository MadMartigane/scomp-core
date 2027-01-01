# Scomp Core Admin UI — Design System

This document is the normative design system specification for `scomp-admin-ui` (`crates/admin-ui/`). All CSS, WASM DOM generation, static assets, and automated UI guardrails (`cargo xtask check-ui`) MUST conform to these rules.

---

## 1. Art Direction

- **Theme**: Dark-only neo-futuristic operations console (`color-scheme: dark`). No light theme toggle or light-mode overrides.
- **Surface Hierarchy**: Deep obsidian canvases (`#050807`) with subtle `1px` architectural grid lines, layered dark emerald-slate panels (`#0b110f`, `#111a17`), and recessed input/code wells (`#070c0a`).
- **Accents**: Ultra-thin `1px` electric neon green (`#39ff88`) hairlines, focus rings, and status indicators. Glows (`--color-accent-glow`, `--color-accent-glow-strong`) are used sparingly on active focus, top panel hairlines, and primary call-to-action hover states.
- **Legibility & Restraint**: High-contrast text, crisp geometric/monospace typography, tabular numerals for IDs and timestamps, and zero decorative bloat or external assets.

---

## 2. Design Tokens

All visual primitives live exclusively inside `@layer tokens { :root { ... } }` in `crates/admin-ui/static/style.css`.

### 2.1 Color Tokens

| Token | Value | Role |
| :--- | :--- | :--- |
| `--color-bg-canvas` | `#050807` | Root viewport background |
| `--color-bg-surface` | `#0b110f` | Primary panel & card surface |
| `--color-bg-elevated` | `#111a17` | Secondary buttons, elevated headers |
| `--color-bg-inset` | `#070c0a` | Inputs, code blocks, mobile table cards |
| `--color-text-primary` | `#e8f5ee` | Primary headings, body copy, table values |
| `--color-text-secondary` | `#9bb8a9` | Subtitles, form labels, column headers |
| `--color-text-muted` | `#769485` | Empty states, revoked rows, secondary metadata |
| `--color-text-inverse` | `#040a07` | Text on solid neon primary buttons |
| `--color-accent-neon` | `#39ff88` | Primary accent, active focus, primary CTA fill |
| `--color-accent-neon-strong` | `#6bffa6` | Primary CTA hover fill |
| `--color-accent-neon-dim` | `#1f8a4c` | Secondary button border, muted neon accents |
| `--color-accent-glow` | `rgba(57, 255, 136, 0.22)` | Subtle neon shadow / focus halo |
| `--color-accent-glow-strong` | `rgba(57, 255, 136, 0.38)` | Strong neon hover/active halo |
| `--color-accent-tint` | `rgba(57, 255, 136, 0.08)` | Table row hover tint & badge fill |
| `--color-grid-line` | `rgba(57, 255, 136, 0.04)` | `1px` architectural background grid |
| `--color-border-subtle` | `#1b2b24` | Hairline panel & table row dividers |
| `--color-border-default` | `#284237` | Input & default control borders |
| `--color-border-accent` | `rgba(57, 255, 136, 0.45)` | Accent borders, secret box, topbar hairline |
| `--color-danger` | `#ff6b7a` | Error text, danger button text |
| `--color-danger-bg` | `#1f0d11` | Error alert & danger button background |
| `--color-danger-border` | `rgba(255, 107, 122, 0.45)` | Error alert & danger button border |
| `--color-warning` | `#f5c451` | Warning status text |
| `--color-warning-bg` | `#1c1608` | Warning container background |
| `--color-warning-border` | `rgba(245, 196, 81, 0.45)` | Warning container border |
| `--color-success` | `#39ff88` | Success status text |
| `--color-success-bg` | `#081c11` | Secret reveal panel background |
| `--color-success-border` | `rgba(57, 255, 136, 0.45)` | Secret reveal panel border |

### 2.2 WCAG 2.1 AA Contrast Matrix (>= 4.5:1)

All foreground/background pairs are verified by `cargo xtask check-ui` against WCAG 2.1 AA (`>= 4.5:1`):

| Foreground | Background | Contrast Ratio |
| :--- | :--- | :--- |
| `--color-text-primary` | `--color-bg-canvas` / `surface` / `elevated` / `inset` | `17.93:1` / `17.00:1` / `15.82:1` / `17.57:1` |
| `--color-text-secondary` | `--color-bg-canvas` / `surface` / `elevated` | `9.41:1` / `8.92:1` / `8.30:1` |
| `--color-text-muted` | `--color-bg-canvas` / `surface` / `elevated` | `6.08:1` / `5.76:1` / `5.36:1` |
| `--color-accent-neon` | `--color-bg-canvas` / `surface` / `elevated` / `inset` | `15.16:1` / `14.38:1` / `13.37:1` / `14.85:1` |
| `--color-text-inverse` | `--color-accent-neon` / `--color-accent-neon-strong` | `15.06:1` / `15.67:1` |
| `--color-danger` | `--color-bg-surface` / `--color-danger-bg` | `6.93:1` / `6.79:1` |
| `--color-warning` | `--color-bg-surface` / `--color-warning-bg` | `11.71:1` / `11.05:1` |
| `--color-success` | `--color-success-bg` | `13.37:1` |

The navigation and Simple/Advanced mode work (section 6) introduced **no new design tokens**: all new CSS reuses the tokens above and only already contrast-checked pairs — the active / pressed / expanded states reuse the `.badge` pairing (`--color-accent-neon` text on `--color-accent-tint` with a `--color-border-accent` border).

---

## 3. Typography & Scale

No external font CDNs are permitted. Typography relies on curated self-contained geometric and technical system stacks (`.woff2` MIME type `font/woff2` is supported in `crates/admin-api/src/assets.rs` if self-hosted fonts are bundled later):

- **Display (`--font-display`)**: `"Space Grotesk", "Eurostile", "DIN Alternate", "Bahnschrift", "Segoe UI", ui-sans-serif, system-ui, -apple-system, sans-serif`
- **Body (`--font-sans`)**: `"Inter", "Bahnschrift", "Segoe UI", ui-sans-serif, system-ui, -apple-system, sans-serif`
- **Monospace (`--font-mono`)**: `"JetBrains Mono", "Fira Code", "Cascadia Mono", "SFMono-Regular", ui-monospace, "Liberation Mono", Menlo, Consolas, monospace`

### Scale & Tracking

- **Fluid Scale (`clamp()`)**: `--text-xs`, `--text-sm`, `--text-base`, `--text-lg`, `--text-xl`, `--text-2xl`.
- **Tracking**: `--tracking-tight: -0.02em`, `--tracking-wide: 0.08em`, `--tracking-wider: 0.14em`.
- **Tabular Numerals**: Data tables, token prefixes, IDs, and timestamps use `font-variant-numeric: tabular-nums` for vertical alignment.

### Spacing, Geometry & Motion

- **Spacing**: `--space-1` (`0.25rem`) through `--space-8` (`2rem`), `--container-max: 72rem`.
- **Radii**: `--radius-xs: 2px`, `--radius-sm: 4px`, `--radius-md: 6px` (sharp neo-futuristic corners).
- **Borders & Shadows**: `--border-hairline: 1px`, `--shadow-panel`, `--shadow-neon-sm`, `--shadow-focus`.
- **Motion**: `--duration-fast: 140ms`, `--duration-base: 220ms`, `--ease-out: cubic-bezier(0.16, 1, 0.3, 1)`.

---

## 4. CSS Architecture

`crates/admin-ui/static/style.css` MUST declare its cascade layers at the top of the file:

```css
@layer reset, tokens, base, layout, components, utilities;
```

- **Strict Tokens-Only Rule**: Raw color literals (`#...`, `rgb(...)`, `rgba(...)`, `hsl(...)`, `hsla(...)`, `oklch(...)`, `oklab(...)`, `hwb(...)`, `lab(...)`, `lch(...)`) are **strictly forbidden** anywhere outside `@layer tokens`.
- **No `!important` hacks**: Layer ordering handles specificity cleanly (the sole exception is `@media (prefers-reduced-motion: reduce)`).
- **No CSS preprocessors or frameworks**: Pure vanilla CSS only.

---

## 5. Mobile-First Layout & Responsive Tables

All styles target `320px` / `375px` viewports by default and progressively enhance upward:

- **Breakpoints**: ONLY `@media (min-width: ...)` queries are permitted (`40rem`, `48rem`, `64rem`). `@media (max-width: ...)` is **strictly forbidden**.
- **Responsive `.data-table`**:
  - **Mobile (`< 48rem`)**: `<thead>` is hidden, `<tbody>` renders as a vertical stack of bordered dark cards (`--color-bg-inset`, `1px solid var(--color-border-subtle)`), and each `<td>` renders its column name via `td::before { content: attr(data-label); }` in uppercase monospace. `overflow-wrap: anywhere` prevents horizontal overflow at `320px`.
  - **Desktop (`>= 48rem`)**: Restores standard `table`, `table-header-group`, `table-row`, and `table-cell` layout, hides `td::before`, and applies subtle `--color-accent-tint` row hover highlighting.
- **Responsive navigation**: below `48rem` a `.nav-menu-toggle` button opens a collapsible `.nav-panel` (`#section-nav-panel`); at `min-width: 48rem` the toggle is hidden and the panel becomes an always-visible horizontal tab bar on its own full-width row inside the sticky `.topbar` (the topbar wraps to give it that row; the tab bar scrolls horizontally via `overflow-x: auto`). Min-width queries only — the `40rem` / `48rem` / `64rem` breakpoints are unchanged.

---

## 6. Component Inventory

Every DOM element generated in `crates/admin-ui/src/` (composition root `lib.rs`, plus `nav.rs`, `mode.rs`, and the section modules) maps to these semantic classes:

- **Auth Shell & Card**: `.auth-shell` -> `.panel.auth-card` containing `.brand-kicker` (`SCOMP // CORE`), `.auth-title`, `.auth-subtitle`, `.stack-form`, and `#error`.
- **Dashboard Shell & Topbar**: `.dashboard-shell` containing `.topbar` (`.brand` with `.brand-dot`, `.topbar-title`, `.badge`, plus `.btn.btn--ghost` sign-out action) and `.dashboard-main`.
- **Navigation**: `.nav-menu-toggle` (button "Menu" added to the `.topbar`, with `aria-expanded`, `aria-controls="section-nav-panel"`, and `aria-label`; `min-width` + `min-height` 44px touch target; hidden at `min-width: 48rem`) and `.nav-panel` / `#section-nav-panel` (`<nav aria-label="Sections">` in the `.topbar` containing 8 `.nav-link` buttons, one per dashboard section in mount order). Mobile: the panel is `display: none` until `.is-open` (collapsible full-width column row); at `min-width: 48rem` it is an always-visible horizontal tab bar on its own full-width row inside the sticky `.topbar` (`overflow-x: auto`). `.nav-link` has `min-height: 44px`; the active section is marked `aria-current="true"` (active styling reuses the `.badge` token pairing).
- **Mode switch**: `.mode-switch` (a `div` in the `.topbar` with `role="group"` and `aria-label="Configuration mode"`) containing two `.mode-option` buttons ("Simple" / "Advanced") with `aria-pressed`. Simple is the default; the choice is persisted in `localStorage` under key `scomp-admin-mode` with a session-only fallback when storage is unavailable; active segment styling reuses the `.badge` token pairing. `.mode-advanced` is the DOM hook class tagging Advanced-only field wrappers: wrapped elements are shown/hidden via the `hidden` attribute (NEVER `disabled`, so form values keep submitting); `required` is removed while hidden and restored via the `data-mode-required` marker; control values are never modified.
  - **Advanced** (tagged via `mark_advanced` in the section modules): harness workdir / turn timeout / idle timeout / permission / args / env + the Capabilities and Health check fieldsets; policy Classifier and Audit fieldsets + output sinks; rule fallbacks / domains / keywords / mime / timeout / permission; task-type TTL override + description.
  - **Simple**: token name; harness name / command / model / enabled; policy strategy / default harness / allow reroute; rule id / position / target harness; task-type name / ACP command / enabled.
  - **Always visible in both modes**: Runtime Status, all tables, Memory, Conversations, and the token secret panel.
- **Hidden-attribute rule**: `@layer utilities { [hidden] { display: none; } }`. Author `display` declarations in `@layer components` (`.field`, `.form-fieldset`, `.checkbox-field`) would otherwise override the UA `[hidden]` rule; `utilities` is the last declared layer, so the rule wins by cascade-layer order without `!important`. It powers both section view-switching and Simple-mode filtering.
- **Panels**: `.panel` with `1px` top neon accent hairline (`::before`), `.panel-header`, and `.panel-title`.
- **Forms & Inputs**: `.stack-form` (vertical), `.inline-form` (stacked on mobile, row-aligned at `min-width: 40rem`), `.form-grid` (1-column mobile, 2-column at `40rem`, 3-column at `64rem`), `.form-fieldset` with `.form-legend`, `.form-actions`, `.field`, `.field-header` (flex row placing `.field-help-toggle` immediately before `.field-label`), `.field-help-toggle` (click-only toggle button with `aria-expanded`, `aria-controls`, `aria-label`, and `.field-help-icon` masked from static `help.svg`), `.field-help` (contextual help text toggled via the HTML `hidden` attribute between label and control), `.input`, `.select`, `.textarea`, and `.checkbox-field` / `.checkbox-group` (all interactive controls maintain `min-height: 44px`).
- **Badges & Status**: `.badge` (accent neon), `.badge--muted` (muted elevated badge for disabled states), and `.status-banner` (`role="status"`, `aria-live="polite"`, hidden via `:empty`).
- **Buttons**:
  - `.btn` (base, `min-height: 44px` on mobile)
  - `.btn--primary` (neon green fill, dark inverse text)
  - `.btn--secondary` (elevated dark fill, dim neon border, neon text)
  - `.btn--danger` (danger background/border/text)
  - `.btn--ghost` (transparent with subtle border/hover)
  - `.btn--sm` (compact action button for table rows)
  - `.btn--block` (full-width button)
- **Alerts**: `.alert.alert--error` (`#error`, `role="alert"`, `aria-live="assertive"`), automatically hidden via `:empty`.
- **Secret Reveal**: `.secret-panel` (`role="status"`, `aria-live="polite"`, hidden via `:empty`) containing `.secret-notice` and `.secret-value` (stacked on mobile, row-aligned at `min-width: 40rem`, wrapping `.secret` with `user-select: all` / `overflow-wrap: anywhere` and the `.btn.btn--secondary.btn--sm` copy button).
- **Tables & States**: `.table-wrap`, `.data-table`, `th[scope="col"]`, `td[data-label]`, `.table-actions`, `.is-revoked` (muted row state for revoked tokens), and `.empty-state`.
- **Runtime Status**: dedicated dashboard section (`.panel` via `section()`) with a fixed active-harness `.data-table` in a `.table-wrap` (Name / Runtime / State / Active turns / Active tasks; value cells carry `td[data-label]`), a configured-harnesses `.data-table` in a `.table-wrap` (Name / Command / Model / Enabled / Runtime) that starts in the `.empty-state` and marks disabled rows `.is-revoked`, and ONE section-local `.alert.alert--error` banner with `role="status"` and `aria-live="polite"`, hidden via `.alert--error:empty` while empty, cleared after a successful poll/reload recovery, and distinct from the global assertive `#error` alert. A single 6 s `set_interval` refreshes existing text nodes only (in-place `set_text_content`; no DOM rebuild or new listeners), and configured rows are pushed once through the existing `load_harnesses`/`sync_harnesses` funnel on mount and explicit admin CRUD (no second config GET, no SQLite polling). No new design tokens or classes are introduced.

---

## 7. Accessibility & Security Rules

- **Keyboard Focus**: Global `:focus-visible` rule with `2px solid var(--color-accent-neon)`, `outline-offset: 2px`, and `--shadow-focus`.
- **Reduced Motion**: `@media (prefers-reduced-motion: reduce)` disables transitions and animations.
- **Touch Targets**: Interactive inputs and buttons maintain `min-height: 44px` on mobile viewports.
- **Live Regions**: `#error` uses `role="alert"` + `aria-live="assertive"`; `.secret-panel` uses `role="status"` + `aria-live="polite"`.
- **State Attributes**: the active section link carries `aria-current="true"`, the mode segments carry `aria-pressed`, and the menu toggle carries `aria-expanded` + `aria-controls="section-nav-panel"`.
- **Stable DOM & No Tooltips**: section switching and Simple/Advanced mode filtering only toggle the `hidden` attribute on existing elements — section DOM is never rebuilt — so the Runtime Status 6 s in-place polling contract (DECISIONS.md P9) is preserved. No tooltips are used; field help stays a click toggle (`.field-help-toggle` with `aria-expanded`).
- **Strict CSP**: `crates/admin-api/src/assets.rs` enforces:
  `default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; frame-ancestors 'none'`
  - Zero inline `<style>` tags or `style="..."` attributes in HTML or Rust.
  - Zero `set_inner_html` / `inner_html` calls in `crates/admin-ui/src/lib.rs` (use `set_text_content` and typed DOM element creation only).
  - Zero external URLs (`http://`, `https://`) or `data:` URIs.

---

## 8. Anti-Drift Verification

Run `cargo xtask check-ui` (also executed automatically by `cargo xtask dist`, `just check-ui`, `just check`, `just ci`, and GitHub Actions CI). It enforces:

1. **Static asset parity**: `UI_STATIC_FILES` in `crates/xtask/src/main.rs` matches all regular files in `crates/admin-ui/static/`.
2. **HTML & CSP hygiene**: `index.html` includes `lang=`, `<meta charset="utf-8">`, `<meta name="viewport"`, and contains no `<style`, `style=`, `http://`, or `https://`.
3. **CSS token discipline**: `style.css` declares `@layer` and `@layer tokens`, with zero raw color literals outside `@layer tokens`.
4. **WCAG 2.1 AA contrast**: All required foreground/background token pairs compute to `>= 4.5:1`.
5. **Accessibility & mobile-first CSS**: Requires `:focus-visible`, `prefers-reduced-motion`, and `@media (min-width:`; forbids `@media (max-width:`.
6. **Rust DOM & CSP hygiene**: Non-test code in `crates/admin-ui/src/lib.rs` forbids `set_inner_html`, `inner_html`, `set_attribute("style"`, `.style()`, `http://`, `https://`, and requires `data-label`, `role`, `aria-live`.
7. **Backend CSP**: `crates/admin-api/src/assets.rs` enforces `default-src 'self'`, `style-src 'self'`, `frame-ancestors 'none'`, and forbids `'unsafe-inline'`.
8. **Normative docs**: `docs/DESIGN_SYSTEM.md` and `AGENTS.md` exist, and `AGENTS.md` references `docs/DESIGN_SYSTEM.md`.
