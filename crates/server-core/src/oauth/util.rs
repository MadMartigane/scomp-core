//! OAuth-shared helpers.

use std::collections::HashMap;

/// Parses a query string or `application/x-www-form-urlencoded` body.
pub(crate) fn parse_form(input: &[u8]) -> HashMap<String, String> {
    form_urlencoded::parse(input)
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}
