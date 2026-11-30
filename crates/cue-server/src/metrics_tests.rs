use super::*;

fn gauges() -> Gauges {
    Gauges {
        active: 2,
        queued: 1,
        scripts: 3,
        config_errors: 0,
    }
}

#[test]
fn counts_finished_runs_by_script_and_state() {
    let m = Metrics::default();
    m.record_run("deploy", "succeeded", Some(1.5));
    m.record_run("deploy", "succeeded", Some(20.0));
    m.record_run("deploy", "failed", Some(0.2));
    m.record_run("hello", "lost", None);
    let out = m.render(&gauges());
    assert!(out.contains("# TYPE cue_runs_total counter\n"), "{out}");
    assert!(
        out.contains("cue_runs_total{script=\"deploy\",state=\"succeeded\"} 2\n"),
        "{out}"
    );
    assert!(out.contains("cue_runs_total{script=\"deploy\",state=\"failed\"} 1\n"));
    assert!(out.contains("cue_runs_total{script=\"hello\",state=\"lost\"} 1\n"));
}

#[test]
fn duration_histogram_is_cumulative() {
    let m = Metrics::default();
    m.record_run("deploy", "succeeded", Some(1.5));
    m.record_run("deploy", "succeeded", Some(20.0));
    m.record_run("deploy", "failed", Some(0.2));
    let out = m.render(&gauges());
    assert!(out.contains("# TYPE cue_run_duration_seconds histogram\n"));
    assert!(
        out.contains("cue_run_duration_seconds_bucket{script=\"deploy\",le=\"0.5\"} 1\n"),
        "{out}"
    );
    assert!(
        out.contains("cue_run_duration_seconds_bucket{script=\"deploy\",le=\"5\"} 2\n"),
        "{out}"
    );
    assert!(
        out.contains("cue_run_duration_seconds_bucket{script=\"deploy\",le=\"30\"} 3\n"),
        "{out}"
    );
    assert!(out.contains("cue_run_duration_seconds_bucket{script=\"deploy\",le=\"+Inf\"} 3\n"));
    assert!(out.contains("cue_run_duration_seconds_count{script=\"deploy\"} 3\n"));
    assert!(
        out.contains("cue_run_duration_seconds_sum{script=\"deploy\"} 21.7\n"),
        "{out}"
    );
}

#[test]
fn gauges_and_build_info() {
    let m = Metrics::default();
    m.record_reload(true);
    m.record_reload(false);
    let out = m.render(&gauges());
    for line in [
        "cue_runs_active 2\n",
        "cue_queue_depth 1\n",
        "cue_scripts 3\n",
        "cue_config_errors 0\n",
        "cue_config_reloads_total 2\n",
        "cue_config_reload_errors_total 1\n",
    ] {
        assert!(out.contains(line), "missing {line:?} in\n{out}");
    }
    assert!(out.contains(&format!(
        "cue_build_info{{version=\"{}\"}} 1\n",
        env!("CARGO_PKG_VERSION")
    )));
}

#[test]
fn label_values_are_escaped() {
    let m = Metrics::default();
    m.record_run("we\"ird\\name\nx", "failed", None);
    let out = m.render(&gauges());
    assert!(out.contains("script=\"we\\\"ird\\\\name\\nx\""), "{out}");
}
