//! Notifications (DESIGN §11.2): run events go to channels (webhook, ntfy,
//! Apprise) chosen by rules in `server.toml` and in script files. Delivery is
//! asynchronous with retries; recent outcomes are kept for the admin API.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cue_core::config::{ChannelConfig, ChannelKind, NotifyRule, ScriptNotify};
use serde::Serialize;
use serde_json::{Value as J, json};

use crate::httpc::HttpClient;
use crate::store::RunRow;

/// Waits between attempts; four attempts in all.
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(30),
];
const KEEP_RECENT: usize = 100;

/// Channels for `event` on a script: server rules (filtered by script id or
/// tag) plus the script's own rules, without duplicates, in rule order.
pub fn targets(
    rules: &[NotifyRule],
    script_rules: &[ScriptNotify],
    script_id: &str,
    tags: &[String],
    event: &str,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |c: &String| {
        if !out.contains(c) {
            out.push(c.clone());
        }
    };
    for r in rules {
        let script_ok = r.scripts.is_empty() || r.scripts.iter().any(|s| s == script_id);
        let tag_ok = r.tags.is_empty() || r.tags.iter().any(|t| tags.contains(t));
        if script_ok && tag_ok && r.on.iter().any(|e| e == event) {
            add(&r.channel);
        }
    }
    for r in script_rules {
        if r.on.iter().any(|e| e == event) {
            add(&r.channel);
        }
    }
    out
}

/// What gets POSTed to a channel.
pub struct Message {
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

/// Header-safe text: printable ASCII only, so names can't inject headers.
fn header_text(s: &str) -> String {
    s.chars()
        .map(|c| if (' '..='~').contains(&c) { c } else { ' ' })
        .collect::<String>()
        .trim()
        .chars()
        .take(200)
        .collect()
}

fn is_bad(event: &str) -> bool {
    matches!(event, "failed" | "timed_out" | "lost" | "killed")
}

pub fn message(kind: ChannelKind, secret: Option<&str>, payload: &J, delivery_id: &str) -> Message {
    let event = payload["event"].as_str().unwrap_or("");
    let run = &payload["run"];
    let s = |v: &J| v.as_str().unwrap_or("").to_string();
    let title = format!(
        "Cue: {} {}",
        s(&run["script_name"]),
        event.replace('_', " ")
    );
    let mut text = format!(
        "Run {} by {}: {}",
        s(&run["id"]),
        s(&run["user"]),
        event.replace('_', " ")
    );
    if let Some(code) = run["exit_code"].as_i64() {
        text += &format!(" (exit code {code})");
    }
    if let Some(err) = run["error"].as_str() {
        text += &format!("\n{err}");
    }
    if let Some(summary) = payload["result"]["summary"].as_str() {
        text += &format!("\n{summary}");
    }
    let bearer = |h: &mut Vec<(&'static str, String)>| {
        if let Some(t) = secret {
            h.push(("authorization", format!("Bearer {}", header_text(t))));
        }
    };
    match kind {
        ChannelKind::Webhook => {
            let body = payload.to_string().into_bytes();
            let mut headers = vec![
                ("content-type", "application/json".to_string()),
                ("x-cue-event", header_text(event)),
                ("x-cue-delivery", header_text(delivery_id)),
            ];
            if let Some(k) = secret {
                headers.push((
                    "x-cue-signature",
                    format!(
                        "sha256={}",
                        crate::secret::hmac_sha256_hex(k.as_bytes(), &body)
                    ),
                ));
            }
            Message { headers, body }
        }
        ChannelKind::Ntfy => {
            let mut headers = vec![
                ("content-type", "text/plain; charset=utf-8".to_string()),
                ("title", header_text(&title)),
                (
                    "priority",
                    if is_bad(event) { "high" } else { "default" }.to_string(),
                ),
                (
                    "tags",
                    match event {
                        "succeeded" => "white_check_mark",
                        e if is_bad(e) => "rotating_light",
                        _ => "information_source",
                    }
                    .to_string(),
                ),
            ];
            if let Some(url) = run["url"].as_str() {
                headers.push(("click", header_text(url)));
            }
            bearer(&mut headers);
            Message {
                headers,
                body: text.into_bytes(),
            }
        }
        ChannelKind::Apprise => {
            let kind = match event {
                "succeeded" => "success",
                e if is_bad(e) => "failure",
                "skipped" | "stopped" | "cancelled" => "warning",
                _ => "info",
            };
            let mut headers = vec![("content-type", "application/json".to_string())];
            bearer(&mut headers);
            Message {
                headers,
                body: json!({ "title": title, "body": text, "type": kind })
                    .to_string()
                    .into_bytes(),
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Delivery {
    pub id: String,
    pub at: i64,
    pub channel: String,
    pub event: String,
    pub run_id: String,
    pub ok: bool,
    pub attempts: u32,
    pub error: Option<String>,
}

pub struct Notifier {
    http: HttpClient,
    channels: BTreeMap<String, ChannelConfig>,
    rules: Vec<NotifyRule>,
    public_url: Option<String>,
    recent: Mutex<VecDeque<Delivery>>,
    /// (run id, event) already handled; the run event stream can repeat.
    seen: Mutex<HashSet<(String, String)>>,
}

/// The event name for a run row, if it's one we notify about.
pub fn event_for(row: &RunRow) -> Option<String> {
    use cue_core::run::RunState;
    if row.state == RunState::Running {
        return Some("started".into());
    }
    if !row.state.is_terminal() {
        return None;
    }
    serde_json::to_value(row.state)
        .ok()?
        .as_str()
        .map(String::from)
}

impl Notifier {
    pub fn new(
        channels: BTreeMap<String, ChannelConfig>,
        rules: Vec<NotifyRule>,
        public_url: Option<String>,
        ca_file: Option<&std::path::Path>,
    ) -> Result<Self, String> {
        Ok(Self {
            http: HttpClient::new(ca_file)?,
            channels,
            rules,
            public_url: public_url.map(|u| u.trim_end_matches('/').to_string()),
            recent: Mutex::new(VecDeque::new()),
            seen: Mutex::new(HashSet::new()),
        })
    }

    pub fn recent(&self) -> Vec<Delivery> {
        let r = self.recent.lock().unwrap_or_else(|p| p.into_inner());
        r.iter().rev().cloned().collect()
    }

    fn record(&self, d: Delivery) {
        let mut r = self.recent.lock().unwrap_or_else(|p| p.into_inner());
        if r.len() >= KEEP_RECENT {
            r.pop_front();
        }
        r.push_back(d);
    }

    fn payload(&self, event: &str, row: &RunRow, result: Option<J>) -> J {
        json!({
            "event": event,
            "run": {
                "id": row.id.to_string(),
                "script_id": row.script_id,
                "script_name": row.script_name,
                "state": row.state,
                "user": row.user,
                "trigger": row.trigger,
                "exit_code": row.exit_code,
                "signal": row.signal,
                "created_at": row.created_at,
                "started_at": row.started_at,
                "ended_at": row.ended_at,
                "error": row.error,
                "url": self.public_url.as_ref().map(|u| format!("{u}/runs/{}", row.id)),
            },
            "result": result,
        })
    }

    /// Send notifications for a run event (once per run and event).
    pub fn dispatch(
        self: &Arc<Self>,
        row: &RunRow,
        script_rules: &[ScriptNotify],
        tags: &[String],
        result: Option<J>,
        personal: &dyn Fn(&str) -> Vec<(String, ChannelConfig)>,
    ) {
        let Some(event) = event_for(row) else { return };
        {
            let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
            if seen.len() > 50_000 {
                seen.clear();
            }
            if !seen.insert((row.id.to_string(), event.clone())) {
                return;
            }
        }
        let mut sends: Vec<(String, ChannelConfig)> = Vec::new();
        for name in targets(&self.rules, script_rules, &row.script_id, tags, &event) {
            match self.channels.get(&name) {
                Some(ch) => sends.push((name, ch.clone())),
                None => crate::warn!(
                    "notify: script {} refers to unknown channel {name:?}",
                    row.script_id
                ),
            }
        }
        // Personal subscriptions (already filtered for visibility by the caller).
        sends.extend(personal(&event));
        if sends.is_empty() {
            return;
        }
        let payload = self.payload(&event, row, result);
        for (name, ch) in sends {
            let me = self.clone();
            let (payload, event, run_id) = (payload.clone(), event.clone(), row.id.to_string());
            tokio::spawn(async move {
                let id = cue_core::ids::RunId::new().to_string();
                let msg = message(ch.kind, ch.secret.as_deref(), &payload, &id);
                let mut attempts = 0u32;
                let error = loop {
                    attempts += 1;
                    let failure = match me.http.post(&ch.url, &msg.headers, msg.body.clone()).await
                    {
                        Ok((status, _)) if (200..300).contains(&status) => break None,
                        Ok((status, body)) => {
                            let detail: String =
                                String::from_utf8_lossy(&body).chars().take(200).collect();
                            format!("HTTP {status}: {detail}")
                        }
                        Err(e) => e,
                    };
                    match RETRY_DELAYS.get(attempts as usize - 1) {
                        Some(d) => tokio::time::sleep(*d).await,
                        None => break Some(failure),
                    }
                };
                if let Some(e) = &error {
                    crate::warn!(
                        "notify: {name} ({event} for run {run_id}) failed after {attempts} attempt(s): {e}"
                    );
                }
                me.record(Delivery {
                    id,
                    at: cue_core::now_ms(),
                    channel: name,
                    event,
                    run_id,
                    ok: error.is_none(),
                    attempts,
                    error,
                });
            });
        }
    }
}

#[cfg(test)]
#[path = "notify_tests.rs"]
mod tests;
