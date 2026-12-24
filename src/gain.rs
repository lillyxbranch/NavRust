use crate::config::*;
use crate::core::*;
use crate::{logline, outln};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
pub struct LogRecord {
    #[serde(default)]
    pub ts: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub raw_chars: u64,
    #[serde(default)]
    pub returned_chars: u64,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub latency_ms: u64,
    #[serde(default)]
    pub error_code: Option<String>,
}

impl LogRecord {
    pub fn epoch(&self) -> Option<i64> {
        chrono::DateTime::parse_from_rfc3339(&self.ts)
            .ok()
            .map(|d| d.timestamp())
    }
}

pub fn parse_duration(s: &str) -> Result<i64, String> {
    let t = s.trim();
    if t.is_empty() {
        return Err("empty duration".into());
    }
    // Preserve the documented shorthand: a bare integer means seconds.
    if let Ok(n) = t.parse::<i64>() {
        return Ok(n);
    }
    let duration = humantime::parse_duration(t)
        .map_err(|e| format!("invalid duration '{s}': {e} (use e.g. 30m, 24h, 7d)"))?;
    i64::try_from(duration.as_secs())
        .map_err(|_| format!("invalid duration '{s}': value is too large"))
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ToolAgg {
    pub calls: u64,
    pub raw_chars: u64,
    pub returned_chars: u64,
    pub truncations: u64,
    pub errors: u64,
    #[serde(skip)]
    latencies: Vec<u64>,
}

impl ToolAgg {
    pub fn saved_pct(&self) -> f64 {
        if self.raw_chars == 0 {
            return 0.0;
        }
        let v =
            (self.raw_chars as f64 - self.returned_chars as f64) / self.raw_chars as f64 * 100.0;
        (v * 100.0).round() / 100.0
    }
    pub fn p50(&self) -> u64 {
        percentile(&self.latencies, 50)
    }
    pub fn p95(&self) -> u64 {
        percentile(&self.latencies, 95)
    }
    fn add(&mut self, r: &LogRecord) {
        self.calls += 1;
        self.raw_chars += r.raw_chars;
        self.returned_chars += r.returned_chars;
        if r.truncated {
            self.truncations += 1;
        }
        if r.error_code.is_some() {
            self.errors += 1;
        }
        self.latencies.push(r.latency_ms);
    }
    pub fn to_json(&self) -> Value {
        json!({
            "calls": self.calls,
            "raw_chars": self.raw_chars,
            "returned_chars": self.returned_chars,
            "saved_pct": self.saved_pct(),
            "truncations": self.truncations,
            "errors": self.errors,
            "latency_p50_ms": self.p50(),
            "latency_p95_ms": self.p95(),
        })
    }
}

pub fn percentile(sorted_source: &[u64], p: u64) -> u64 {
    if sorted_source.is_empty() {
        return 0;
    }
    let mut v = sorted_source.to_vec();
    v.sort_unstable();
    let n = v.len() as u64;
    let rank = (p * n).div_ceil(100).max(1).min(n); // ceil(p/100*n)
    v[(rank - 1) as usize]
}

#[derive(Debug, Default)]
pub struct GainAgg {
    pub tools: BTreeMap<String, ToolAgg>,
    pub total: ToolAgg,
}

/// Aggregate per-tool and overall call, char, truncation, error and latency stats.
pub fn aggregate(records: &[LogRecord]) -> GainAgg {
    let mut agg = GainAgg::default();
    for r in records {
        agg.total.add(r);
        agg.tools.entry(r.tool.clone()).or_default().add(r);
    }
    agg
}

fn load_file_records(path: &Path, out: &mut Vec<LogRecord>) {
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };
    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<LogRecord>(line) {
            out.push(rec);
        }
    }
}

pub fn load_records(dir: &Path) -> Vec<LogRecord> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "jsonl").unwrap_or(false))
        .collect();
    paths.sort();
    for p in paths {
        load_file_records(&p, &mut out);
    }
    out
}

pub fn run_gain(since: Option<&str>, format: &str) -> i32 {
    run_gain_with_root(resolve_root(), since, format)
}

fn gain_cutoff(since: Option<&str>) -> Result<Option<i64>, i32> {
    let Some(s) = since else {
        return Ok(None);
    };
    match parse_duration(s) {
        Ok(d) => Ok(Some(chrono::Utc::now().timestamp() - d)),
        Err(e) => {
            logline!("{{\"error\":{{\"code\":\"INVALID_ARGS\",\"message\":\"{e}\",\"hint\":\"use e.g. --since 7d\"}}}}");
            Err(2)
        }
    }
}

fn filter_gain_records(all: Vec<LogRecord>, cutoff: Option<i64>) -> Vec<LogRecord> {
    all.into_iter()
        .filter(|r| match cutoff {
            Some(cut) => r.epoch().map(|ts| ts >= cut).unwrap_or(false),
            None => true,
        })
        .collect()
}

fn render_gain_json(root: &Path, since: Option<&str>, agg: &GainAgg) {
    let mut tools_obj = serde_json::Map::new();
    for (name, t) in &agg.tools {
        tools_obj.insert(name.clone(), t.to_json());
    }
    let out = json!({
        "root": root.to_string_lossy(),
        "since": since,
        "total": agg.total.to_json(),
        "tools": tools_obj,
    });
    outln!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
}

fn render_gain_text(root: &Path, since: Option<&str>, agg: &GainAgg) {
    outln!("navrust gain for {}", root.display());
    if let Some(s) = since {
        outln!("since: {}", s);
    }
    outln!("tools:");
    if agg.tools.is_empty() {
        outln!("  (no logged queries yet; run `navrust serve` and make some calls)");
    }
    for (name, t) in &agg.tools {
        outln!(
            "  {}: calls={} raw_chars={} returned_chars={} saved={:.2}% truncations={} errors={} latency_p50_ms={} latency_p95_ms={}",
            name,
            t.calls,
            t.raw_chars,
            t.returned_chars,
            t.saved_pct(),
            t.truncations,
            t.errors,
            t.p50(),
            t.p95()
        );
    }
    let t = &agg.total;
    outln!(
        "total: calls={} raw_chars={} returned_chars={} saved={:.2}% truncations={} errors={} latency_p50_ms={} latency_p95_ms={}",
        t.calls,
        t.raw_chars,
        t.returned_chars,
        t.saved_pct(),
        t.truncations,
        t.errors,
        t.p50(),
        t.p95()
    );
    outln!("totals:");
    outln!("  calls={}", t.calls);
    outln!("  raw_chars={}", t.raw_chars);
    outln!("  returned_chars={}", t.returned_chars);
    outln!("  saved={:.2}%", t.saved_pct());
    outln!("  truncations={}", t.truncations);
    outln!("  errors={}", t.errors);
    outln!("  latency_p50_ms={}", t.p50());
    outln!("  latency_p95_ms={}", t.p95());
}

pub fn run_gain_with_root(root: std::path::PathBuf, since: Option<&str>, format: &str) -> i32 {
    let loaded = match LoadedConfig::load_with_workspace_root(&root) {
        Ok(loaded) => loaded,
        Err(e) => {
            logline!("{e}");
            return 1;
        }
    };
    let cutoff = match gain_cutoff(since) {
        Ok(cutoff) => cutoff,
        Err(code) => return code,
    };
    let dir = state_dir_for_config(&root, &loaded.config);
    let all = load_records(&dir);
    let records = filter_gain_records(all, cutoff);
    let agg = aggregate(&records);
    match format {
        "json" => render_gain_json(&root, since, &agg),
        _ => render_gain_text(&root, since, &agg),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(tool: &str, raw: u64, ret: u64, lat: u64, err: Option<&str>, trunc: bool) -> LogRecord {
        LogRecord {
            ts: "2026-12-24T00:00:00+00:00".into(),
            tool: tool.into(),
            target: Some("X".into()),
            raw_chars: raw,
            returned_chars: ret,
            truncated: trunc,
            latency_ms: lat,
            error_code: err.map(|s| s.to_string()),
        }
    }

    #[test]
    fn gain_aggregation_synthetic() {
        let recs = vec![
            rec("definition", 1000, 200, 10, None, false),
            rec("definition", 1000, 200, 30, None, true),
            rec("references", 5000, 8000, 20, None, true),
            rec("outline", 0, 0, 5, Some("BACKEND_FAILED"), false),
        ];
        let agg = aggregate(&recs);
        assert_eq!(agg.total.calls, 4);
        assert_eq!(agg.total.raw_chars, 7000);
        assert_eq!(agg.total.returned_chars, 8400);
        assert_eq!(agg.total.truncations, 2);
        assert_eq!(agg.total.errors, 1);
        assert_eq!(agg.tools["definition"].calls, 2);
        assert_eq!(agg.tools["definition"].saved_pct(), 80.0);
        assert_eq!(agg.tools["definition"].p50(), 10);
        assert_eq!(agg.tools["definition"].p95(), 30);
        assert_eq!(agg.total.p50(), 10); // sorted 5,10,20,30 ceil(50%*4)=2nd
        assert_eq!(agg.total.p95(), 30);
        let total_json = agg.total.to_json();
        assert_eq!(total_json["calls"], 4);
        assert!(total_json.get("session").is_none());
        assert!(total_json.get("stub_hits").is_none());
        assert!(total_json.get("replay_weighted_tokens").is_none());
    }

    #[test]
    fn duration_parsing() {
        assert_eq!(parse_duration("30m").unwrap(), 1800);
        assert_eq!(parse_duration("24h").unwrap(), 86400);
        assert_eq!(parse_duration("7d").unwrap(), 604800);
        assert_eq!(parse_duration("1w").unwrap(), 604800);
        assert_eq!(parse_duration("1h30m").unwrap(), 5400);
        assert_eq!(parse_duration("3600").unwrap(), 3600);
        assert!(parse_duration("7x").is_err());
        assert!(parse_duration("").is_err());
        assert!(parse_duration("h").is_err());
    }

    #[test]
    fn percentile_edges() {
        assert_eq!(percentile(&[], 50), 0);
        assert_eq!(percentile(&[42], 95), 42);
        assert_eq!(percentile(&[1, 2, 3, 4], 50), 2);
        assert_eq!(percentile(&[1, 2, 3, 4], 95), 4);
    }
}
