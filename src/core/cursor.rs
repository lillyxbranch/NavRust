use super::{sha256_hex, NResult, NavError, CODE_INVALID_CURSOR};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const DEFAULT_MAX_CHARS: usize = 8000;
pub const MIN_MAX_CHARS: usize = 1000;
pub const MAX_MAX_CHARS: usize = 32000;
pub const CURSOR_VERSION: u32 = 2;
pub fn clamp_max_chars(v: Option<i64>) -> usize {
    let n = v.unwrap_or(DEFAULT_MAX_CHARS as i64);
    n.clamp(MIN_MAX_CHARS as i64, MAX_MAX_CHARS as i64) as usize
}

/// Cursor v2: `{v:2, off, qhash, total, fp}` where `fp` is a fingerprint of the
/// ordered result set (uri/line/col tuples for location lists, rendered-line
/// hash for outline, source hash + rendered-line hash for source pages).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CursorData {
    pub v: u32,
    pub off: usize,
    pub qhash: String,
    pub total: usize,
    #[serde(default)]
    pub fp: String,
}
pub fn encode_cursor(c: &CursorData) -> String {
    let bytes = serde_json::to_vec(c).unwrap_or_default();
    URL_SAFE_NO_PAD.encode(bytes)
}
pub fn decode_cursor(s: &str) -> NResult<CursorData> {
    let trimmed = s.trim().trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD.decode(trimmed).map_err(|e| {
        NavError::new(
            CODE_INVALID_CURSOR,
            format!("cursor is not valid base64url: {e}"),
            "pass back the exact cursor returned by a previous truncated call",
        )
    })?;
    let c: CursorData = serde_json::from_slice(&bytes).map_err(|e| {
        NavError::new(
            CODE_INVALID_CURSOR,
            format!("cursor payload is invalid: {e}"),
            "pass back the exact cursor returned by a previous truncated call",
        )
    })?;
    if c.v != CURSOR_VERSION {
        return Err(NavError::new(
            CODE_INVALID_CURSOR,
            format!(
                "unsupported cursor version {} (expected {})",
                c.v, CURSOR_VERSION
            ),
            "re-run the query without a cursor",
        ));
    }
    Ok(c)
}
pub fn query_hash(tool: &str, normalized: &Value) -> String {
    let s = format!(
        "{}\n{}",
        tool,
        serde_json::to_string(normalized).unwrap_or_default()
    );
    sha256_hex(&s)[..16].to_string()
}

/// Prefix of a fingerprint used in user-facing error messages.
pub fn short_fingerprint(fp: &str) -> &str {
    let end = fp
        .char_indices()
        .nth(12)
        .map(|(i, _)| i)
        .unwrap_or(fp.len());
    &fp[..end]
}

/// Fingerprint of an ordered rendered-line list (outline, source pages, ...).
pub fn fingerprint_lines(lines: &[String]) -> String {
    let mut h = Sha256::new();
    for l in lines {
        h.update(l.as_bytes());
        h.update(b"\n");
    }
    hex::encode(h.finalize())
}

/// Fingerprint of ordered `(uri/path, line, col)` result tuples (location lists).
pub fn fingerprint_locations(locs: &[(String, u64, u64)]) -> String {
    let mut h = Sha256::new();
    for (p, l, c) in locs {
        h.update(p.as_bytes());
        h.update(b":");
        h.update(l.to_string().as_bytes());
        h.update(b":");
        h.update(c.to_string().as_bytes());
        h.update(b"\n");
    }
    hex::encode(h.finalize())
}

/// Validate an optional serialized cursor against the current query, result
/// count and result-set fingerprint, returning the 0-based item offset.
pub fn validate_cursor_offset(
    raw: Option<&str>,
    qhash: &str,
    total: usize,
    fingerprint: &str,
) -> NResult<usize> {
    let cur = match raw {
        None => return Ok(0),
        Some(c) => decode_cursor(c)?,
    };
    if cur.qhash != qhash {
        return Err(NavError::stale_cursor(format!(
            "cursor was issued for a different query (expected qhash {}, cursor qhash {}); changing target form, kind, glob or other query arguments changes the query hash",
            qhash, cur.qhash
        )));
    }
    if cur.total != total {
        return Err(NavError::stale_cursor(format!(
            "stale cursor: expected total {}, actual total {} (expected fingerprint {}, actual fingerprint {})",
            cur.total, total, cur.fp, fingerprint
        )));
    }
    if cur.fp != fingerprint {
        return Err(NavError::stale_cursor(format!(
            "stale cursor: result fingerprint changed (expected {}, actual {})",
            cur.fp, fingerprint
        )));
    }
    let offset = cur.off;
    if offset > total {
        return Err(NavError::new(
            CODE_INVALID_CURSOR,
            format!("cursor offset {} is beyond total {}", offset, total),
            "re-run the query without a cursor",
        ));
    }
    if offset == total && total > 0 {
        return Err(NavError::new(
            CODE_INVALID_CURSOR,
            "cursor offset equals total; no further page exists".to_string(),
            "re-run the query without a cursor",
        ));
    }
    Ok(cur.off)
}

/// Build the cursor v2 payload for a page starting at `offset`.
pub fn build_cursor(offset: usize, qhash: &str, total: usize, fingerprint: &str) -> String {
    encode_cursor(&CursorData {
        v: CURSOR_VERSION,
        off: offset,
        qhash: qhash.to_string(),
        total,
        fp: fingerprint.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        shape_page, OversizePolicy, ShapeRequest, ShapedPage, CODE_INVALID_CURSOR,
        CODE_STALE_CURSOR,
    };
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use serde_json::json;

    fn shape_with(
        items: &[String],
        max_chars: usize,
        cursor_raw: Option<&str>,
        qhash: &str,
        fingerprint: &str,
    ) -> NResult<ShapedPage> {
        shape_page(ShapeRequest {
            items,
            item_groups: None,
            group_summary: None,
            header_lines: &[],
            footer_lines: &[],
            max_chars,
            cursor_raw,
            qhash,
            fingerprint,
            oversize: OversizePolicy::TruncateItem,
        })
    }

    fn cursor_for(off: usize, qhash: &str, total: usize, fp: &str) -> String {
        encode_cursor(&CursorData {
            v: CURSOR_VERSION,
            off,
            qhash: qhash.to_string(),
            total,
            fp: fp.to_string(),
        })
    }

    fn assert_round_trip_and_v1() {
        let c = CursorData {
            v: CURSOR_VERSION,
            off: 42,
            qhash: "abc123".into(),
            total: 100,
            fp: "abcd".into(),
        };
        let enc = encode_cursor(&c);
        assert!(!enc.contains('+') && !enc.contains('/') && !enc.contains('='));
        assert_eq!(decode_cursor(&enc).unwrap(), c);
        assert!(decode_cursor("!!!not-base64!!!").is_err());
        let v1 = URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&json!({"v":1,"off":0,"qhash":"x","total":1})).unwrap());
        assert_eq!(decode_cursor(&v1).unwrap_err().code, CODE_INVALID_CURSOR);
    }

    fn assert_stale_total(items: &[String], qh: &str, fp: &str) {
        let cur = cursor_for(2, qh, 999, fp);
        let err = shape_with(items, 8000, Some(&cur), qh, fp).unwrap_err();
        assert_eq!(err.code, CODE_STALE_CURSOR);
        assert!(err.message.contains("999") && err.message.contains("10"));
    }

    fn assert_stale_qhash(items: &[String], qh: &str, fp: &str) {
        let cur2 = cursor_for(2, "deadbeef", 10, fp);
        let err2 = shape_with(items, 8000, Some(&cur2), qh, fp).unwrap_err();
        assert_eq!(err2.code, CODE_STALE_CURSOR);
    }

    fn assert_changed_locations(items: &[String], qh: &str, fp: &str) {
        let changed: Vec<String> = (0..10).map(|i| format!("other-{}", i)).collect();
        let fp2 = fingerprint_lines(&changed);
        let cur3 = cursor_for(2, qh, items.len(), fp);
        let err3 = shape_with(&changed, 8000, Some(&cur3), qh, &fp2).unwrap_err();
        assert_eq!(err3.code, CODE_STALE_CURSOR);
        assert!(err3.message.contains(short_fingerprint(fp)));
        assert!(err3.message.contains(short_fingerprint(&fp2)));
    }

    fn assert_full_fingerprints_for_matching_prefix(items: &[String], qh: &str) {
        let shared_prefix = "a".repeat(64);
        let other_full = format!("{}b", "a".repeat(63));
        let cur4 = cursor_for(0, qh, 10, &shared_prefix);
        let err4 = shape_with(items, 8000, Some(&cur4), qh, &other_full).unwrap_err();
        assert!(err4.message.contains(&shared_prefix), "{}", err4.message);
        assert!(err4.message.contains(&other_full), "{}", err4.message);
        assert_eq!(
            short_fingerprint(&shared_prefix),
            short_fingerprint(&other_full)
        );
    }

    #[test]
    fn budget_is_clamped_between_floor_and_cap() {
        assert_eq!(clamp_max_chars(None), 8000);
        assert_eq!(clamp_max_chars(Some(10)), 1000);
        assert_eq!(clamp_max_chars(Some(999999)), 32000);
        assert_eq!(clamp_max_chars(Some(5000)), 5000);
    }

    #[test]
    fn cursor_round_trip_and_stale_errors() {
        assert_round_trip_and_v1();
        let items: Vec<String> = (0..10).map(|i| format!("item-{}", i)).collect();
        let qh = query_hash("references", &json!({"target":{"symbol":"X"}}));
        let fp = fingerprint_lines(&items);
        assert_stale_total(&items, &qh, &fp);
        assert_stale_qhash(&items, &qh, &fp);
        assert_changed_locations(&items, &qh, &fp);
        assert_full_fingerprints_for_matching_prefix(&items, &qh);
    }

    fn first_page_cursor(items: &[String], qh: &str, fp: &str) -> String {
        let p1 = shape_with(items, 1000, None, qh, fp).unwrap();
        p1.text
            .lines()
            .find_map(|l| l.strip_prefix("cursor: ").map(str::to_string))
            .expect("first page should be truncated")
    }

    #[test]
    fn max_chars_changes_do_not_invalidate_cursor_and_query_change_is_explained() {
        let items: Vec<String> = (0..80)
            .map(|i| format!("item-{i} with enough text to paginate"))
            .collect();
        let qh = query_hash(
            "symbol_search",
            &json!({"query": "value", "kind": null, "glob": null}),
        );
        let fp = fingerprint_lines(&items);
        let cur = first_page_cursor(&items, &qh, &fp);
        let p2 = shape_with(&items, 2000, Some(&cur), &qh, &fp).unwrap();
        assert!(p2.text.contains("total: 80"), "{}", p2.text);
        let other_qh = query_hash(
            "symbol_search",
            &json!({"query": "value", "kind": "method", "glob": null}),
        );
        let err = shape_with(&items, 1000, Some(&cur), &other_qh, &fp).unwrap_err();
        assert_eq!(err.code, CODE_STALE_CURSOR);
        assert!(err.message.contains("target form"), "{}", err.message);
        assert!(err.message.contains("kind"), "{}", err.message);
        assert!(err.message.contains("glob"), "{}", err.message);
    }
}
