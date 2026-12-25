//! Core domain types and helpers: errors, path/state resolution, cursor v2
//! pagination, target parsing, classification and argument accessors.

mod args;
mod classify;
mod cursor;
mod error;
mod kind;
mod page;
mod path;
mod process;
mod target;

pub use args::{get_bool_arg, get_cursor_arg, req_string_arg};
pub use classify::{
    classify_group_at_with_globs, classify_group_with_globs, compile_glob, default_test_globs,
    format_ambiguous, is_bench_path, module_name_is_test, Candidate, TestGlobs, TestRange,
    DEFAULT_TEST_GLOBS, GROUP_ORDER, KNOWN_TOOL_NAMES,
};
pub use cursor::{
    build_cursor, clamp_max_chars, decode_cursor, encode_cursor, fingerprint_lines,
    fingerprint_locations, query_hash, short_fingerprint, validate_cursor_offset, CursorData,
    CURSOR_VERSION, DEFAULT_MAX_CHARS, MAX_MAX_CHARS, MIN_MAX_CHARS,
};
pub use error::{
    NResult, NavError, CODE_AMBIGUOUS, CODE_BACKEND_FAILED, CODE_DAEMON_DOWN,
    CODE_DAEMON_NO_RESPONSE, CODE_INDEXING_TIMEOUT, CODE_INVALID_ARGS, CODE_INVALID_CURSOR,
    CODE_INVALID_TARGET, CODE_NOT_FOUND, CODE_PROTOCOL_ERROR, CODE_ROOT_MISMATCH,
    CODE_STALE_CURSOR, CODE_TOOL_DISABLED,
};
pub use kind::{
    accepted_kinds_hint, canonical_kind_token, effective_symbol_kind, looks_like_macro_rules_line,
    looks_like_type_alias_line, normalize_symbol_kind, parse_kind_filter, KindFilter,
    ACCEPTED_KIND_TOKENS,
};
pub(crate) use page::page_header_lines;
pub use page::{shape_page, OversizePolicy, ShapeRequest, ShapedPage};
pub use path::{
    canonical, default_state_base, default_state_base_from, expand_tilde, expand_tilde_with_home,
    home_dir, path_to_file_uri, resolve_root, root_hash, sha256_hex, socket_path_for,
    socket_path_with_env, state_dir_for,
};
pub use process::send_sigterm;
pub use target::{parse_target, target_summary, Target};
