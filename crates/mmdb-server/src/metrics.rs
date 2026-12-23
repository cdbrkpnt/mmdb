//! Process-level request metrics and OpenMetrics rendering.

use std::collections::BTreeMap;
use std::fmt::Write;

use parking_lot::Mutex;

const BUCKETS: &[f64] = &[0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];

#[derive(Default)]
struct Inner {
    requests: BTreeMap<(String, u16), u64>,
    buckets: Vec<u64>,
    sum: f64,
    count: u64,
}

pub struct Metrics {
    inner: Mutex<Inner>,
    started: std::time::Instant,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    pub fn new() -> Metrics {
        Metrics { inner: Mutex::new(Inner { buckets: vec![0; BUCKETS.len()], ..Default::default() }), started: std::time::Instant::now() }
    }

    pub fn observe(&self, route: &str, status: u16, seconds: f64) {
        let mut g = self.inner.lock();
        *g.requests.entry((route.to_string(), status)).or_default() += 1;
        for (i, b) in BUCKETS.iter().enumerate() {
            if seconds <= *b {
                g.buckets[i] += 1;
            }
        }
        g.sum += seconds;
        g.count += 1;
    }

    /// Render everything in OpenMetrics text format. `engine_stats` is the
    /// engine's stats document; only numeric fields are emitted.
    pub fn render(&self, engine_stats: &serde_json::Value) -> String {
        let mut out = String::new();
        if let Some(m) = engine_stats.as_object() {
            for (k, v) in m {
                if let Some(n) = v.as_f64() {
                    let name = format!("mmdb_{}", k.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect::<String>());
                    let _ = writeln!(out, "# TYPE {name} gauge\n{name} {n}");
                }
            }
        }
        let g = self.inner.lock();
        let _ = writeln!(out, "# TYPE mmdb_http_requests_total counter");
        for ((route, status), n) in &g.requests {
            let _ = writeln!(out, "mmdb_http_requests_total{{route=\"{route}\",status=\"{status}\"}} {n}");
        }
        let _ = writeln!(out, "# TYPE mmdb_http_request_duration_seconds histogram");
        for (i, b) in BUCKETS.iter().enumerate() {
            let _ = writeln!(out, "mmdb_http_request_duration_seconds_bucket{{le=\"{b}\"}} {}", g.buckets[i]);
        }
        let _ = writeln!(out, "mmdb_http_request_duration_seconds_bucket{{le=\"+Inf\"}} {}", g.count);
        let _ = writeln!(out, "mmdb_http_request_duration_seconds_sum {}", g.sum);
        let _ = writeln!(out, "mmdb_http_request_duration_seconds_count {}", g.count);
        let _ = writeln!(out, "# TYPE mmdb_process_uptime_seconds gauge\nmmdb_process_uptime_seconds {}", self.started.elapsed().as_secs_f64());
        out.push_str("# EOF\n");
        out
    }
}
