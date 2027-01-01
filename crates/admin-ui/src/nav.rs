//! Section navigation for the admin dashboard: one-section-at-a-time view
//! switching, a mobile menu / desktop tab bar, and hash-based routing.
//!
//! The dashboard mounts eight `.panel` sections as direct children of
//! `.dashboard-main`. [`mount_nav`] discovers them in document order, pairs
//! them with [`SECTIONS`] by position, and verifies each panel's
//! `.panel-title` text equals the expected label. On any count or title
//! mismatch it reports an error and leaves all sections visible — graceful
//! degradation, no panic.
//!
//! The URL hash is untrusted input: it is only ever mapped through the
//! [`parse_hash`] whitelist of known slugs. Raw hash strings are never
//! injected into DOM text, attributes, or selectors, and `set_hash` is only
//! ever called with known [`SECTIONS`] slugs.

use wasm_bindgen::prelude::*;
use web_sys::{Element, Event};

use crate::{
    add_class, append, button, element_with_class, elements, has_class, on_click, remove_class,
    report,
};

/// The eight dashboard sections in `render_dashboard` mount order as
/// `(slug, label)` pairs. Each label must equal the `.panel-title` text of
/// the corresponding panel exactly; [`mount_nav`] verifies this at mount.
pub(crate) const SECTIONS: [(&str, &str); 8] = [
    ("runtime-status", "Runtime Status"),
    ("tokens", "API tokens"),
    ("harnesses", "ACP Harnesses"),
    ("policy", "Router Policy"),
    ("rules", "MCP Tools & ACP Routing Rules"),
    ("task-types", "Task Types"),
    ("memory", "Memory"),
    ("conversations", "Conversations"),
];

/// Id of the `<nav>` panel, referenced by the menu toggle's `aria-controls`.
const NAV_PANEL_ID: &str = "section-nav-panel";
/// Selector discovering the dashboard panels as direct children of `main`.
/// The `#error` alert is a `<p class="alert">`, not a `.panel`, so it is
/// excluded and stays visible in every navigation state.
const PANEL_SELECTOR: &str = ":scope > .panel";
/// Selector for a panel's title element, used to verify the pairing.
const TITLE_SELECTOR: &str = ".panel-title";
/// Class toggled on the nav panel for the mobile menu.
const OPEN_CLASS: &str = "is-open";

/// Builds the section navigation inside `topbar` — a menu toggle plus a
/// `<nav>` panel with one link per section — and switches `main` to one
/// visible section at a time, with hash-based routing.
///
/// The panels are discovered as direct `.panel` children of `main` and
/// paired with [`SECTIONS`] by document order; each panel's `.panel-title`
/// text is verified against the expected label. On any mismatch the error
/// is reported and all sections stay visible with no navigation (graceful
/// degradation, no panic).
pub(crate) fn mount_nav(topbar: &Element, main: &Element) -> Result<(), JsValue> {
    // Verify the panel pairing before building any navigation UI: on a
    // mismatch, report the error and leave all sections visible with no
    // navigation — graceful degradation, no panic.
    let panels = elements(main, PANEL_SELECTOR)?;
    if let Err(message) = verify_panels(&panels) {
        report(Err(JsValue::from_str(&message)));
        return Ok(());
    }

    // Menu toggle and nav panel with one link per section.
    let toggle = button("Menu", "nav-menu-toggle")?;
    toggle.set_attribute("aria-expanded", "false")?;
    toggle.set_attribute("aria-controls", NAV_PANEL_ID)?;
    toggle.set_attribute("aria-label", "Menu: section navigation")?;

    let nav_panel = element_with_class("nav", "nav-panel", None)?;
    nav_panel.set_id(NAV_PANEL_ID);
    nav_panel.set_attribute("aria-label", "Sections")?;

    let mut links = Vec::with_capacity(SECTIONS.len());
    for &(_, label) in SECTIONS.iter() {
        let link = button(label, "nav-link")?;
        append(&nav_panel, &link)?;
        links.push(link);
    }

    // Append at the end of the topbar without reordering existing children
    // (brand, mode switch, Sign out); DOM order in render_dashboard drives
    // the visual, focus, and AT order — no CSS `order` properties.
    append(topbar, &toggle)?;
    append(topbar, &nav_panel)?;

    // Initial state: the (untrusted) URL hash, else the first section.
    let initial = current_hash_index().unwrap_or(0);
    show_section(&panels, &links, initial)?;

    // Nav-link clicks: show the section, update the hash with the known
    // slug, and close the mobile panel.
    for (index, link) in links.iter().enumerate() {
        let panels_ref = panels.clone();
        let links_ref = links.clone();
        let nav_panel_ref = nav_panel.clone();
        let toggle_ref = toggle.clone();
        on_click(link, move || {
            report(activate_section(
                &panels_ref,
                &links_ref,
                &nav_panel_ref,
                &toggle_ref,
                index,
            ));
        })?;
    }

    // Menu toggle: flip the mobile panel open/closed.
    let nav_panel_ref = nav_panel.clone();
    let toggle_ref = toggle.clone();
    on_click(&toggle, move || {
        report(toggle_panel(&nav_panel_ref, &toggle_ref));
    })?;

    listen_hashchange(main, &panels, &links)?;
    Ok(())
}

/// Verifies that `panels` pair with [`SECTIONS`] by document order: same
/// count, and each panel's `.panel-title` text equals the expected label.
/// Returns `Err(message)` on any mismatch.
fn verify_panels(panels: &[Element]) -> Result<(), String> {
    if panels.len() != SECTIONS.len() {
        return Err(format!(
            "section navigation mismatch: expected {} panels, found {}",
            SECTIONS.len(),
            panels.len()
        ));
    }
    for (panel, &(slug, label)) in panels.iter().zip(SECTIONS.iter()) {
        let title = panel
            .query_selector(TITLE_SELECTOR)
            .ok()
            .flatten()
            .and_then(|title| title.text_content());
        let found = title.as_deref().unwrap_or("<missing>");
        if found != label {
            return Err(format!(
                "section navigation mismatch: expected panel title {label:?} (slug {slug:?}), found {found:?}"
            ));
        }
    }
    Ok(())
}

/// Shows only the panel at `index`: sets `hidden` on every other panel and
/// marks the matching nav link with `aria-current="true"`, removing it from
/// the others. Idempotent; out-of-range indices are a no-op.
fn show_section(panels: &[Element], links: &[Element], index: usize) -> Result<(), JsValue> {
    if index >= panels.len() || index >= links.len() {
        // Defensive no-op: callers only pass indices within SECTIONS.
        return Ok(());
    }
    for (position, panel) in panels.iter().enumerate() {
        if position == index {
            panel.remove_attribute("hidden")?;
        } else {
            panel.set_attribute("hidden", "")?;
        }
    }
    for (position, link) in links.iter().enumerate() {
        if position == index {
            link.set_attribute("aria-current", "true")?;
        } else {
            link.remove_attribute("aria-current")?;
        }
    }
    Ok(())
}

/// Activates section `index` from a nav-link click: shows the section, writes
/// the known slug to the URL hash, and closes the mobile panel.
fn activate_section(
    panels: &[Element],
    links: &[Element],
    nav_panel: &Element,
    toggle: &Element,
    index: usize,
) -> Result<(), JsValue> {
    show_section(panels, links, index)?;
    set_hash(index)?;
    close_panel(nav_panel, toggle)
}

/// Writes the known section slug to the URL hash as `#/<slug>`. Only ever
/// called with indices into [`SECTIONS`], so the hash value is always a
/// whitelisted slug — never raw untrusted input.
fn set_hash(index: usize) -> Result<(), JsValue> {
    let Some(&(slug, _)) = SECTIONS.get(index) else {
        return Ok(());
    };
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("no window available"))?;
    window.location().set_hash(&format!("/{slug}"))
}

/// Maps the current URL hash through [`parse_hash`]; `None` when the window
/// or the hash is unavailable.
fn current_hash_index() -> Option<usize> {
    let window = web_sys::window()?;
    let hash = window.location().hash().ok()?;
    parse_hash(&hash)
}

/// Parses an untrusted URL hash into a section index. Accepts `#/slug` and
/// `#slug`; unknown or empty hashes yield `None`. Only known [`SECTIONS`]
/// slugs ever map to an index.
fn parse_hash(hash: &str) -> Option<usize> {
    let rest = hash.strip_prefix('#')?;
    let slug = rest.strip_prefix('/').unwrap_or(rest);
    SECTIONS.iter().position(|&(known, _)| known == slug)
}

/// Applies the current URL hash: shows the matching section, else section 0.
fn apply_hash(panels: &[Element], links: &[Element]) -> Result<(), JsValue> {
    let index = current_hash_index().unwrap_or(0);
    show_section(panels, links, index)
}

/// Registers the single `hashchange` listener on `window`. The closure
/// captures `main` and returns early when it is no longer connected, so
/// listeners from previous mounts (login/sign-out cycles) stay inert.
fn listen_hashchange(main: &Element, panels: &[Element], links: &[Element]) -> Result<(), JsValue> {
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("no window available"))?;
    let main_ref = main.clone();
    let panels_ref = panels.to_vec();
    let links_ref = links.to_vec();
    let closure = Closure::<dyn FnMut(Event)>::new(move |_| {
        if !main_ref.is_connected() {
            // Stale mount: the captured dashboard DOM is detached.
            return;
        }
        report(apply_hash(&panels_ref, &links_ref));
    });
    window.add_event_listener_with_callback("hashchange", closure.as_ref().unchecked_ref())?;
    closure.forget();
    Ok(())
}

/// Toggles the mobile nav panel: flips the `is-open` class and `aria-expanded`.
fn toggle_panel(nav_panel: &Element, toggle: &Element) -> Result<(), JsValue> {
    if has_class(nav_panel, OPEN_CLASS) {
        close_panel(nav_panel, toggle)?;
    } else {
        add_class(nav_panel, OPEN_CLASS);
        toggle.set_attribute("aria-expanded", "true")?;
    }
    Ok(())
}

/// Closes the mobile nav panel: removes `is-open` and resets `aria-expanded`.
fn close_panel(nav_panel: &Element, toggle: &Element) -> Result<(), JsValue> {
    remove_class(nav_panel, OPEN_CLASS);
    toggle.set_attribute("aria-expanded", "false")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hash_rejects_empty_missing_and_unknown_hashes() {
        assert_eq!(parse_hash(""), None);
        assert_eq!(parse_hash("#"), None);
        assert_eq!(parse_hash("#/"), None);
        assert_eq!(parse_hash("rules"), None);
        assert_eq!(parse_hash("#unknown"), None);
        assert_eq!(parse_hash("#/unknown"), None);
        assert_eq!(parse_hash("#/rules/extra"), None);
    }

    #[test]
    fn parse_hash_accepts_every_slug_with_and_without_leading_slash() {
        for (index, &(slug, _)) in SECTIONS.iter().enumerate() {
            assert_eq!(parse_hash(&format!("#/{slug}")), Some(index));
            assert_eq!(parse_hash(&format!("#{slug}")), Some(index));
        }
    }

    #[test]
    fn sections_have_eight_unique_slugs() {
        assert_eq!(SECTIONS.len(), 8);
        let mut slugs: Vec<&str> = SECTIONS.iter().map(|&(slug, _)| slug).collect();
        slugs.sort_unstable();
        slugs.dedup();
        assert_eq!(slugs.len(), SECTIONS.len());
    }
}
