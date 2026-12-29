//! What a request or an answer lists in its headers, and which content coding its sender takes.
use axum::http::{HeaderMap, header};

/// Each entry of the lists `name` holds.
pub fn said(headers: &HeaderMap, name: header::HeaderName) -> impl Iterator<Item = &str> {
    let values = headers.get_all(name).iter();
    values
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
}

/// Whether whoever sent `headers` takes an answer in `coding`.
pub fn taken(headers: &HeaderMap, coding: &str) -> bool {
    said(headers, header::ACCEPT_ENCODING).any(|entry| takes(entry, coding))
}

fn takes(entry: &str, coding: &str) -> bool {
    let mut said = entry.split(';').map(str::trim);
    let named = said
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(coding));
    let refused = said
        .filter_map(|said| said.strip_prefix("q="))
        .any(|weight| weight.parse() == Ok(0.0));
    named && !refused
}
