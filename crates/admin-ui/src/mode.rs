//! Simple/Advanced configuration mode: state, persistence, and field filtering.
//!
//! The mode is a single untrusted string persisted in `localStorage` under
//! [`MODE_STORAGE_KEY`]; nothing else (no secrets, no tokens) is ever stored.
//! Advanced-only field wrappers are tagged with the `mode-advanced` class by
//! the section modules via [`mark_advanced`].

use wasm_bindgen::prelude::*;
use web_sys::{Element, Storage};

use crate::{add_class, append, button, element_with_class, elements, on_click, report};

/// `localStorage` key holding the persisted mode string ("simple"/"advanced").
/// Only this mode string is ever stored here — never secrets or tokens.
pub(crate) const MODE_STORAGE_KEY: &str = "scomp-admin-mode";

/// CSS class tagging a wrapper element as Advanced-only.
const ADVANCED_CLASS: &str = "mode-advanced";

/// Attribute stamped on controls whose `required` flag was removed in Simple
/// mode, so Advanced mode can restore it.
const REQUIRED_MARKER: &str = "data-mode-required";

/// Simple/Advanced configuration mode. Simple is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Simple,
    Advanced,
}

impl Mode {
    /// The persisted string form of the mode.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Mode::Simple => "simple",
            Mode::Advanced => "advanced",
        }
    }

    /// Parses the untrusted stored value. Only `"advanced"` selects Advanced;
    /// `None`, `"simple"`, and any unknown/garbage value fall back to Simple.
    pub(crate) fn parse(stored: Option<&str>) -> Mode {
        match stored {
            Some("advanced") => Mode::Advanced,
            _ => Mode::Simple,
        }
    }
}

/// Tags `wrapper` as Advanced-only by appending the `mode-advanced` class.
///
/// Idempotent and preserving existing classes (e.g. `field`, `form-fieldset`).
/// This is the only API section modules use to tag Advanced-only fields.
pub(crate) fn mark_advanced(wrapper: &Element) -> Result<(), JsValue> {
    add_class(wrapper, ADVANCED_CLASS);
    Ok(())
}

/// Builds the mode segmented control inside `topbar` and applies the persisted
/// (or default Simple) mode to `main`.
///
/// Storage access is best-effort: when `localStorage` is unavailable or the
/// stored value is missing or garbage, the control mounts in Simple mode,
/// session-only, with no panic and no user-facing error.
pub(crate) fn mount_mode_control(topbar: &Element, main: &Element) -> Result<(), JsValue> {
    let switch = element_with_class("div", "mode-switch", None)?;
    switch.set_attribute("role", "group")?;
    switch.set_attribute("aria-label", "Configuration mode")?;

    let simple = button("Simple", "mode-option")?;
    let advanced = button("Advanced", "mode-option")?;
    append(&switch, &simple)?;
    append(&switch, &advanced)?;
    append(topbar, &switch)?;

    let mode = load_mode();
    set_pressed(&simple, &advanced, mode)?;
    apply_mode(main, mode)?;

    for (target, next_mode) in [(&simple, Mode::Simple), (&advanced, Mode::Advanced)] {
        let main_ref = main.clone();
        let simple_ref = simple.clone();
        let advanced_ref = advanced.clone();
        on_click(target, move || {
            report(switch_mode(
                &main_ref,
                &simple_ref,
                &advanced_ref,
                next_mode,
            ));
        })?;
    }

    Ok(())
}

/// Switches to `mode`: re-applies field visibility on `main`, updates
/// `aria-pressed` on both buttons, and best-effort persists the choice
/// (storage errors are ignored; the mode then stays session-only).
fn switch_mode(
    main: &Element,
    simple: &Element,
    advanced: &Element,
    mode: Mode,
) -> Result<(), JsValue> {
    apply_mode(main, mode)?;
    set_pressed(simple, advanced, mode)?;
    persist_mode(mode);
    Ok(())
}

/// Sets `aria-pressed` on both mode buttons to reflect the active `mode`.
fn set_pressed(simple: &Element, advanced: &Element, mode: Mode) -> Result<(), JsValue> {
    let (simple_pressed, advanced_pressed) = match mode {
        Mode::Simple => ("true", "false"),
        Mode::Advanced => ("false", "true"),
    };
    simple.set_attribute("aria-pressed", simple_pressed)?;
    advanced.set_attribute("aria-pressed", advanced_pressed)?;
    Ok(())
}

/// Reads the persisted mode, falling back to Simple on any storage failure or
/// unrecognized value (session-only, no error surfaced).
fn load_mode() -> Mode {
    Mode::parse(stored_mode().as_deref())
}

/// Reads the persisted mode string best-effort: `None` when the window,
/// `localStorage`, or the stored value is unavailable.
fn stored_mode() -> Option<String> {
    local_storage()?.get_item(MODE_STORAGE_KEY).ok().flatten()
}

/// Best-effort persistence of the mode string; storage errors are ignored
/// (the mode then stays session-only).
fn persist_mode(mode: Mode) {
    if let Some(storage) = local_storage() {
        let _ = storage.set_item(MODE_STORAGE_KEY, mode.as_str());
    }
}

/// The `localStorage` handle, or `None` when unavailable.
fn local_storage() -> Option<Storage> {
    web_sys::window()?.local_storage().ok()?
}

/// Collects `root` itself when it matches `selector`, plus its matching
/// descendants. Used where a tagged wrapper may itself be a form control.
fn elements_inclusive(root: &Element, selector: &str) -> Result<Vec<Element>, JsValue> {
    let mut collected = elements(root, selector)?;
    if root.matches(selector)? {
        collected.push(root.clone());
    }
    Ok(collected)
}

/// Applies `mode` to every `.mode-advanced` descendant of `main`.
///
/// Simple sets the `hidden` attribute on each tagged wrapper and removes
/// `required` from its controls, stamping `data-mode-required` so Advanced can
/// restore it. Advanced removes `hidden` and restores `required` on the
/// stamped controls. Control values and checked state are never touched and
/// controls are never disabled. Idempotent.
fn apply_mode(main: &Element, mode: Mode) -> Result<(), JsValue> {
    let selector = format!(".{ADVANCED_CLASS}");
    for wrapper in elements(main, &selector)? {
        match mode {
            Mode::Simple => hide_advanced(&wrapper)?,
            Mode::Advanced => show_advanced(&wrapper)?,
        }
    }
    Ok(())
}

/// Hides one Advanced-only wrapper (Simple mode) and disarms the `required`
/// flag of every required control inside it — the wrapper itself included when
/// it is a control — stamping `data-mode-required` on each for restoration.
fn hide_advanced(wrapper: &Element) -> Result<(), JsValue> {
    wrapper.set_attribute("hidden", "")?;
    let selector = "input[required], select[required], textarea[required]";
    for control in elements_inclusive(wrapper, selector)? {
        control.remove_attribute("required")?;
        control.set_attribute(REQUIRED_MARKER, "")?;
    }
    Ok(())
}

/// Shows one Advanced-only wrapper (Advanced mode) and restores the `required`
/// flag of every previously disarmed control inside it — the wrapper itself
/// included when it carries the marker.
fn show_advanced(wrapper: &Element) -> Result<(), JsValue> {
    wrapper.remove_attribute("hidden")?;
    let selector = format!("[{REQUIRED_MARKER}]");
    for control in elements_inclusive(wrapper, &selector)? {
        control.set_attribute("required", "")?;
        control.remove_attribute(REQUIRED_MARKER)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_defaults_to_simple_for_anything_but_advanced() {
        assert_eq!(Mode::parse(Some("advanced")), Mode::Advanced);
        assert_eq!(Mode::parse(Some("simple")), Mode::Simple);
        assert_eq!(Mode::parse(None), Mode::Simple);
        assert_eq!(Mode::parse(Some("garbage")), Mode::Simple);
        assert_eq!(Mode::parse(Some("")), Mode::Simple);
        assert_eq!(Mode::parse(Some("Advanced")), Mode::Simple);
        assert_eq!(Mode::parse(Some(" advanced ")), Mode::Simple);
    }

    #[test]
    fn as_str_round_trips_through_parse() {
        assert_eq!(Mode::Simple.as_str(), "simple");
        assert_eq!(Mode::Advanced.as_str(), "advanced");
        for mode in [Mode::Simple, Mode::Advanced] {
            assert_eq!(Mode::parse(Some(mode.as_str())), mode);
        }
    }
}
