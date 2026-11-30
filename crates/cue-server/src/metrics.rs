//! Prometheus metrics (DESIGN §15), text exposition format 0.0.4, written by
//! hand (no metrics crate). Counters live in memory and reset on restart, as
//! Prometheus expects; gauges are computed at scrape time.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;

/// Upper bounds (seconds) for run duration buckets: 100ms to 3h.
const BUCKETS: [f64; 12] = [
    0.1, 0.5, 1.0, 5.0, 10.0, 30.0, 60.0, 300.0, 600.0, 1800.0, 3600.0, 10800.0,
];

#[derive(Default)]
struct Histogram {
    counts: [u64; BUCKETS.len()],
    sum: f64,
    count: u64,
}

#[derive(Default)]
struct Inner {
    runs: BTreeMap<(String, String), u64>,
    durations: BTreeMap<String, Histogram>,
    reloads: u64,
    reload_errors: u64,
}

#[derive(Default)]
pub struct Metrics(Mutex<Inner>);

/// Values read at scrape time.
pub struct Gauges {
    pub active: i64,
    pub queued: i64,
    pub scripts: usize,
    pub config_errors: usize,
}

fn header(o: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(o, "# HELP {name} {help}\n# TYPE {name} {kind}");
}

fn escape(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Shortest float formatting Prometheus accepts ("5", "0.5", "21.7").
fn num(v: f64) -> String {
    let s = format!("{v}");
    s.strip_suffix(".0").map(String::from).unwrap_or(s)
}

impl Metrics {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A run reached a terminal state; `duration_s` if it actually ran.
    pub fn record_run(&self, script: &str, state: &str, duration_s: Option<f64>) {
        let mut m = self.inner();
        *m.runs
            .entry((script.to_string(), state.to_string()))
            .or_default() += 1;
        if let Some(d) = duration_s.filter(|d| d.is_finite() && *d >= 0.0) {
            let h = m.durations.entry(script.to_string()).or_default();
            for (i, le) in BUCKETS.iter().enumerate() {
                if d <= *le {
                    h.counts[i] += 1;
                }
            }
            h.sum += d;
            h.count += 1;
        }
    }

    pub fn record_reload(&self, had_errors: bool) {
        let mut m = self.inner();
        m.reloads += 1;
        if had_errors {
            m.reload_errors += 1;
        }
    }

    pub fn render(&self, g: &Gauges) -> String {
        let m = self.inner();
        let mut o = String::new();
        header(&mut o, "cue_build_info", "gauge", "Cue version.");
        let _ = writeln!(
            o,
            "cue_build_info{{version=\"{}\"}} 1",
            env!("CARGO_PKG_VERSION")
        );

        header(
            &mut o,
            "cue_runs_total",
            "counter",
            "Finished runs by script and final state.",
        );
        for ((script, state), n) in &m.runs {
            let _ = writeln!(
                o,
                "cue_runs_total{{script=\"{}\",state=\"{}\"}} {n}",
                escape(script),
                escape(state)
            );
        }

        header(
            &mut o,
            "cue_run_duration_seconds",
            "histogram",
            "Wall-clock duration of finished runs.",
        );
        for (script, h) in &m.durations {
            let s = escape(script);
            for (i, le) in BUCKETS.iter().enumerate() {
                let _ = writeln!(
                    o,
                    "cue_run_duration_seconds_bucket{{script=\"{s}\",le=\"{}\"}} {}",
                    num(*le),
                    h.counts[i]
                );
            }
            let _ = writeln!(
                o,
                "cue_run_duration_seconds_bucket{{script=\"{s}\",le=\"+Inf\"}} {}",
                h.count
            );
            let _ = writeln!(
                o,
                "cue_run_duration_seconds_sum{{script=\"{s}\"}} {}",
                num((h.sum * 1000.0).round() / 1000.0)
            );
            let _ = writeln!(
                o,
                "cue_run_duration_seconds_count{{script=\"{s}\"}} {}",
                h.count
            );
        }

        for (name, help, v) in [
            (
                "cue_runs_active",
                "Runs currently running.",
                g.active.to_string(),
            ),
            (
                "cue_queue_depth",
                "Runs waiting for a free slot.",
                g.queued.to_string(),
            ),
            (
                "cue_scripts",
                "Scripts loaded from config.",
                g.scripts.to_string(),
            ),
            (
                "cue_config_errors",
                "Config files currently failing to load.",
                g.config_errors.to_string(),
            ),
        ] {
            header(&mut o, name, "gauge", help);
            let _ = writeln!(o, "{name} {v}");
        }
        header(
            &mut o,
            "cue_config_reloads_total",
            "counter",
            "Config reloads.",
        );
        let _ = writeln!(o, "cue_config_reloads_total {}", m.reloads);
        header(
            &mut o,
            "cue_config_reload_errors_total",
            "counter",
            "Config reloads that had errors.",
        );
        let _ = writeln!(o, "cue_config_reload_errors_total {}", m.reload_errors);
        o
    }
}

#[cfg(test)]
#[path = "metrics_tests.rs"]
mod tests;
