//! Opt-in paging for administration listings (v0.3.0 M7).
//!
//! `GET /api/users` and the members of `GET /api/groups/{id}` accept a text
//! filter, a page size and an offset. Without a page size a listing answers
//! as before (every row), so existing clients (CLI, Terraform, scripts) see
//! no change; the dashboard always asks for a page and shows the total.

use axum::http::{HeaderMap, HeaderValue, StatusCode};

/// Largest page.
pub(crate) const MAX_LIMIT: u32 = 500;
/// Largest offset (deeper pages are refused, not scanned).
pub(crate) const MAX_OFFSET: u32 = 1_000_000;
/// Longest text filter, in characters.
pub(crate) const MAX_QUERY_CHARS: usize = 200;
/// Response header with the number of rows matching the filter.
pub(crate) const TOTAL_HEADER: &str = "x-total-count";
/// Response header set when a listing stopped at its server-side cap.
pub(crate) const TRUNCATED_HEADER: &str = "x-checkgate-truncated";

/// A validated page request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Page {
    /// `ILIKE` pattern for the text filter (wildcards escaped), if any.
    pub pattern: Option<String>,
    /// Rows per page; `None` = every row (the pre-M7 behaviour).
    pub limit: Option<i64>,
    pub offset: i64,
}

impl Page {
    /// Validates raw parameters: `limit` 1–[`MAX_LIMIT`], `offset` at most
    /// [`MAX_OFFSET`], `q` at most [`MAX_QUERY_CHARS`] characters (blank =
    /// no filter).
    pub(crate) fn parse(
        q: Option<&str>,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<Self, &'static str> {
        let limit = match limit {
            None => None,
            Some(n) if (1..=MAX_LIMIT).contains(&n) => Some(i64::from(n)),
            Some(_) => return Err("limit must be from 1 to 500"),
        };
        let offset = offset.unwrap_or(0);
        if offset > MAX_OFFSET {
            return Err("offset is too large");
        }
        let pattern = match q.map(str::trim).filter(|t| !t.is_empty()) {
            None => None,
            Some(t) if t.chars().count() > MAX_QUERY_CHARS => {
                return Err("the search text is too long");
            }
            Some(t) => Some(like_pattern(t)),
        };
        Ok(Self {
            pattern,
            limit,
            offset: i64::from(offset),
        })
    }

    /// Whether the caller asked for a page (and so gets a total).
    pub(crate) fn paged(&self) -> bool {
        self.limit.is_some()
    }
}

/// `%text%` with `\`, `%` and `_` escaped (the default `ILIKE` escape).
pub(crate) fn like_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len().saturating_add(2));
    out.push('%');
    for ch in text.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

/// Headers carrying a listing's total.
pub(crate) fn total_headers(total: i64) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(TOTAL_HEADER, HeaderValue::from(total));
    headers
}

/// `400` for invalid paging parameters.
pub(crate) fn bad_page(msg: &'static str) -> (StatusCode, axum::Json<serde_json::Value>) {
    (
        StatusCode::BAD_REQUEST,
        axum::Json(serde_json::json!({ "error": msg, "code": "invalid_page" })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_validate() {
        assert_eq!(
            Page::parse(None, None, None).unwrap(),
            Page {
                pattern: None,
                limit: None,
                offset: 0
            }
        );
        let p = Page::parse(Some("  a_b%  "), Some(50), Some(100)).unwrap();
        assert_eq!(p.pattern.as_deref(), Some("%a\\_b\\%%"));
        assert_eq!((p.limit, p.offset, p.paged()), (Some(50), 100, true));
        assert!(
            Page::parse(Some("   "), None, None)
                .unwrap()
                .pattern
                .is_none()
        );
        assert!(Page::parse(None, Some(0), None).is_err());
        assert!(Page::parse(None, Some(501), None).is_err());
        assert!(Page::parse(None, None, Some(1_000_001)).is_err());
        assert!(Page::parse(Some(&"x".repeat(201)), None, None).is_err());
        assert!(Page::parse(Some(&"é".repeat(200)), None, None).is_ok());
    }
}
