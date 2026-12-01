//! Config model and loader (DESIGN §5–§6, §14).
//!
//! `load_scripts` reads `<config_dir>/scripts/**/*.toml`, validates every
//! file independently (a bad file never hides good ones) and compiles each
//! into a [`Script`] with parsed templates and a dependency-ordered param list.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ids::ScriptId;
use crate::params::{self, Opt};
use crate::template::{self, Element, Part};
use crate::units;

// ---------------------------------------------------------------------------
// Raw TOML model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptDef {
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub group: Option<String>,
    pub command: Vec<String>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default)]
    pub timeout: Option<String>,
    #[serde(default)]
    pub stop_grace: Option<String>,
    #[serde(default)]
    pub max_concurrent: Option<u32>,
    #[serde(default)]
    pub on_limit: OnLimit,
    #[serde(default)]
    pub concurrency_key: Option<String>,
    #[serde(default)]
    pub max_output: Option<String>,
    #[serde(default)]
    pub max_artifacts: Option<String>,
    #[serde(default)]
    pub os_user: Option<String>,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub collect: Vec<String>,
    #[serde(default)]
    pub allow_secret_inputs: bool,
    #[serde(default)]
    pub retention: ScriptRetention,
    #[serde(default)]
    pub schedules: Vec<ScheduleDef>,
    #[serde(default)]
    pub notify: Vec<ScriptNotify>,
    #[serde(default)]
    pub params: Vec<ParamDef>,
}

/// Run events a notification rule can match (DESIGN §11.2).
pub const NOTIFY_EVENTS: [&str; 9] = [
    "started",
    "succeeded",
    "failed",
    "stopped",
    "killed",
    "timed_out",
    "lost",
    "cancelled",
    "skipped",
];

fn check_events(on: &[String]) -> Result<(), String> {
    if on.is_empty() {
        return Err("`on` needs at least one event".into());
    }
    match on.iter().find(|e| !NOTIFY_EVENTS.contains(&e.as_str())) {
        Some(bad) => Err(format!(
            "unknown event {bad:?} (expected one of: {})",
            NOTIFY_EVENTS.join(", ")
        )),
        None => Ok(()),
    }
}

/// `[[notify]]` in a script file: send these events to a channel.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptNotify {
    pub on: Vec<String>,
    pub channel: String,
}

/// What to do when a schedule's time passed while Cue was down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OnMissed {
    /// Wait for the next time (default).
    #[default]
    Skip,
    /// Run once now, however many times were missed.
    RunOnce,
}

/// `[[schedules]]` in a script file (DESIGN §11.1).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleDef {
    pub name: Option<String>,
    pub when: String,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub params: BTreeMap<String, toml::Value>,
    #[serde(default)]
    pub on_missed: OnMissed,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Recorded as the run's user. File schedules are trusted config.
    pub run_as: Option<String>,
}

fn yes() -> bool {
    true
}

/// A validated schedule.
#[derive(Debug, Clone)]
pub struct Schedule {
    pub name: String,
    pub when_src: String,
    pub when: crate::cron::When,
    pub timezone: String,
    pub tz: crate::tz::Tz,
    pub params: serde_json::Map<String, serde_json::Value>,
    pub on_missed: OnMissed,
    pub enabled: bool,
    pub run_as: String,
}

pub fn toml_to_json(v: &toml::Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        toml::Value::String(s) => J::String(s.clone()),
        toml::Value::Integer(i) => J::from(*i),
        toml::Value::Float(f) => serde_json::Number::from_f64(*f)
            .map(J::Number)
            .unwrap_or(J::Null),
        toml::Value::Boolean(b) => J::Bool(*b),
        toml::Value::Datetime(d) => J::String(d.to_string()),
        toml::Value::Array(a) => J::Array(a.iter().map(toml_to_json).collect()),
        toml::Value::Table(t) => J::Object(
            t.iter()
                .map(|(k, v)| (k.clone(), toml_to_json(v)))
                .collect(),
        ),
    }
}

/// Per-script overrides of the global retention limits (DESIGN §11.4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptRetention {
    pub keep_days: Option<u32>,
    pub keep_runs: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OnLimit {
    #[default]
    Queue,
    Reject,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ParamDef {
    pub name: String,
    #[serde(flatten)]
    pub kind: ParamKind,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: Option<toml::Value>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub visible_if: Option<BTreeMap<String, toml::Value>>,
    /// Whatever else was written; anything not valid for the type is an
    /// error (serde can't `deny_unknown_fields` with a flattened enum).
    #[serde(flatten)]
    pub rest: BTreeMap<String, toml::Value>,
}

/// Parameter types (DESIGN §6.1).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ParamKind {
    Text {
        #[serde(default)]
        multiline: bool,
        #[serde(default)]
        pattern: Option<String>,
        #[serde(default)]
        min_len: Option<usize>,
        #[serde(default)]
        max_len: Option<usize>,
        #[serde(default)]
        validate: Option<Validator>,
    },
    Secret,
    Int {
        #[serde(default)]
        min: Option<i64>,
        #[serde(default)]
        max: Option<i64>,
    },
    Float {
        #[serde(default)]
        min: Option<f64>,
        #[serde(default)]
        max: Option<f64>,
    },
    Bool,
    Choice {
        options: SourceDef,
        #[serde(default)]
        allow_custom: bool,
    },
    MultiChoice {
        options: SourceDef,
        #[serde(default)]
        min: Option<usize>,
        #[serde(default)]
        max: Option<usize>,
    },
    Date,
    Datetime,
    Path {
        options: SourceDef,
    },
    File {
        /// Largest accepted upload (default 10 MB).
        #[serde(default)]
        max_size: Option<String>,
        /// Allowed file name extensions, e.g. `[".csv"]` (empty: any).
        #[serde(default)]
        accept: Vec<String>,
    },
}

impl ParamKind {
    /// Keys this type accepts besides the common ones.
    pub fn keys(&self) -> &'static [&'static str] {
        match self {
            Self::Text { .. } => &["multiline", "pattern", "min_len", "max_len", "validate"],
            Self::Int { .. } | Self::Float { .. } => &["min", "max"],
            Self::Choice { .. } => &["options", "allow_custom"],
            Self::MultiChoice { .. } => &["options", "min", "max"],
            Self::Path { .. } => &["options"],
            Self::File { .. } => &["max_size", "accept"],
            Self::Secret | Self::Bool | Self::Date | Self::Datetime => &[],
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Text { .. } => "text",
            Self::Secret => "secret",
            Self::Int { .. } => "int",
            Self::Float { .. } => "float",
            Self::Bool => "bool",
            Self::Choice { .. } => "choice",
            Self::MultiChoice { .. } => "multi_choice",
            Self::Date => "date",
            Self::Datetime => "datetime",
            Self::Path { .. } => "path",
            Self::File { .. } => "file",
        }
    }

    pub fn is_list(&self) -> bool {
        matches!(self, Self::MultiChoice { .. })
    }

    pub fn source(&self) -> Option<&SourceDef> {
        match self {
            Self::Choice { options, .. }
            | Self::MultiChoice { options, .. }
            | Self::Path { options } => Some(options),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Validator {
    Ipv4,
    Ipv6,
    Cidr,
    Email,
    Url,
    Hostname,
}

/// `options = ["a", "b"]` or `options = { static | command | files = ..., ttl, timeout, max_bytes }`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum SourceDef {
    List(Vec<toml::Value>),
    Table(SourceTable),
}

impl Default for SourceDef {
    fn default() -> Self {
        Self::List(vec![])
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SourceTable {
    #[serde(rename = "static")]
    pub static_: Option<Vec<toml::Value>>,
    pub command: Option<Vec<String>>,
    pub files: Option<FilesDef>,
    pub ttl: Option<String>,
    pub timeout: Option<String>,
    pub max_bytes: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FilesDef {
    pub root: String,
    #[serde(default)]
    pub glob: Option<String>,
    #[serde(default)]
    pub dirs: bool,
}

// ---------------------------------------------------------------------------
// Compiled model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Script {
    pub id: ScriptId,
    pub path: PathBuf,
    /// FNV-1a of the file contents; recorded on every run.
    pub hash: String,
    pub name: String,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub group: Option<String>,
    pub command: Vec<Element>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, Vec<Part>)>,
    pub timeout: Option<Duration>,
    pub stop_grace: Duration,
    pub max_concurrent: Option<u32>,
    pub on_limit: OnLimit,
    pub concurrency_key: Option<Vec<Part>>,
    pub max_output: Option<u64>,
    /// Size limit for `$RUN_ARTIFACTS_DIR` (falls back to `[runner] max_artifacts`).
    pub max_artifacts: Option<u64>,
    /// Unix user the script runs as (falls back to `[runner] os_user`).
    pub os_user: Option<String>,
    pub retention: ScriptRetention,
    /// Declared artifact patterns (shown as placeholders when missing).
    pub artifacts: Vec<String>,
    /// Run on a PTY with a live terminal in the UI (needs `run_interactive`).
    pub interactive: bool,
    /// Templated absolute globs copied into the artifacts at exit.
    pub collect: Vec<Vec<Part>>,
    pub schedules: Vec<Schedule>,
    pub notify: Vec<ScriptNotify>,
    pub params: Vec<Param>,
    /// Indices into `params`, dependencies first.
    pub order: Vec<usize>,
}

impl Script {
    pub fn param(&self, name: &str) -> Option<&Param> {
        self.params.iter().find(|p| p.name == name)
    }
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub kind: ParamKind,
    pub label: Option<String>,
    pub description: Option<String>,
    pub required: bool,
    pub default: Option<params::Value>,
    pub group: Option<String>,
    pub visible_if: Option<BTreeMap<String, toml::Value>>,
    pub source: Option<Source>,
    pub pattern: Option<regex::Regex>,
    /// Params this one depends on (source refs + `visible_if` keys).
    pub deps: BTreeSet<String>,
}

/// Default `max_size` for file parameters.
pub const DEFAULT_UPLOAD_MAX: u64 = 10 << 20;

impl Param {
    /// For `file` parameters: the size limit and allowed extensions.
    pub fn upload_limits(&self) -> Option<(u64, &[String])> {
        match &self.kind {
            ParamKind::File { max_size, accept } => Some((
                max_size
                    .as_deref()
                    .and_then(|s| units::parse_size(s).ok())
                    .unwrap_or(DEFAULT_UPLOAD_MAX),
                accept,
            )),
            _ => None,
        }
    }
}
#[derive(Debug, Clone)]
pub enum Source {
    Static(Vec<Opt>),
    Command {
        argv: Vec<Element>,
        ttl: Duration,
        timeout: Duration,
        max_bytes: u64,
    },
    Files {
        root: Vec<Part>,
        glob: String,
        dirs: bool,
    },
}

impl Source {
    pub fn is_dynamic(&self) -> bool {
        !matches!(self, Source::Static(_))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigError {
    pub file: PathBuf,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct Loaded {
    pub scripts: BTreeMap<String, Arc<Script>>,
    pub errors: Vec<ConfigError>,
}

// ---------------------------------------------------------------------------
// Loader
// ---------------------------------------------------------------------------

fn toml_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        {
            continue;
        }
        if p.is_dir() {
            toml_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "toml") {
            out.push(p);
        }
    }
}

/// Paths and mtimes of every script file, for change detection.
pub fn script_fingerprint(config_dir: &Path) -> Vec<(PathBuf, Option<std::time::SystemTime>)> {
    let mut files = Vec::new();
    toml_files(&config_dir.join("scripts"), &mut files);
    files.push(config_dir.join("access.toml"));
    files
        .into_iter()
        .map(|f| {
            let m = std::fs::metadata(&f).and_then(|m| m.modified()).ok();
            (f, m)
        })
        .collect()
}

/// Load and validate every script under `<config_dir>/scripts`.
pub fn load_scripts(config_dir: &Path) -> Loaded {
    let root = config_dir.join("scripts");
    let mut files = Vec::new();
    toml_files(&root, &mut files);
    let mut loaded = Loaded::default();
    for file in files {
        let rel = file.strip_prefix(&root).unwrap_or(&file);
        let derived_id = rel
            .with_extension("")
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(".");
        match load_script(&file, &derived_id) {
            Ok(script) => {
                let id = script.id.to_string();
                match loaded.scripts.entry(id) {
                    std::collections::btree_map::Entry::Occupied(e) => {
                        loaded.errors.push(ConfigError {
                            file: file.clone(),
                            message: format!("duplicate script id {:?}", e.key()),
                        })
                    }
                    std::collections::btree_map::Entry::Vacant(v) => {
                        v.insert(Arc::new(script));
                    }
                }
            }
            Err(messages) => {
                loaded
                    .errors
                    .extend(messages.into_iter().map(|message| ConfigError {
                        file: file.clone(),
                        message,
                    }))
            }
        }
    }
    loaded
}

fn load_script(file: &Path, derived_id: &str) -> Result<Script, Vec<String>> {
    let bytes = std::fs::read(file).map_err(|e| vec![format!("cannot read file: {e}")])?;
    let text = std::str::from_utf8(&bytes).map_err(|_| vec!["file is not UTF-8".to_string()])?;
    let def: ScriptDef =
        toml::from_str(text).map_err(|e| vec![e.to_string().trim().to_string()])?;
    compile(def, file, derived_id, &bytes)
}

/// Collects errors instead of failing on the first one.
struct Errs(Vec<String>);

impl Errs {
    fn push(&mut self, msg: impl Into<String>) {
        self.0.push(msg.into());
    }
    fn take<T>(&mut self, r: Result<T, String>) -> Option<T> {
        r.map_err(|e| self.push(e)).ok()
    }
}

type Kinds<'a> = BTreeMap<&'a str, &'a ParamKind>;

fn compile(
    def: ScriptDef,
    file: &Path,
    derived_id: &str,
    bytes: &[u8],
) -> Result<Script, Vec<String>> {
    let mut e = Errs(Vec::new());
    let id = e.take(ScriptId::new(def.id.as_deref().unwrap_or(derived_id)));

    let mut kinds: Kinds = BTreeMap::new();
    for p in &def.params {
        if !valid_param_name(&p.name) {
            e.push(format!(
                "invalid parameter name {:?}: use letters, digits and '_', starting with a letter",
                p.name
            ));
        }
        if kinds.insert(p.name.as_str(), &p.kind).is_some() {
            e.push(format!("duplicate parameter {:?}", p.name));
        }
    }

    if def.command.is_empty() {
        e.push("command must not be empty");
    }
    let command = e
        .take(template::parse_all(&def.command).map_err(|m| format!("command: {m}")))
        .unwrap_or_default();
    check_element_refs("command", &command, &kinds, &mut e);

    let mut env = Vec::new();
    for (k, v) in &def.env {
        if k.is_empty() || k.contains(['=', '\0']) {
            e.push(format!("invalid env var name {k:?}"));
        }
        if let Some(parts) = e.take(template::parse_inline(v).map_err(|m| format!("env.{k}: {m}")))
        {
            check_inline_refs(&format!("env.{k}"), &parts, &kinds, &mut e);
            env.push((k.clone(), parts));
        }
    }

    let concurrency_key = def.concurrency_key.as_deref().and_then(|k| {
        let parts =
            e.take(template::parse_inline(k).map_err(|m| format!("concurrency_key: {m}")))?;
        check_inline_refs("concurrency_key", &parts, &kinds, &mut e);
        for r in template::part_refs(&parts) {
            if matches!(kinds.get(r), Some(ParamKind::Secret)) {
                e.push(format!(
                    "concurrency_key references secret parameter {r:?}; keys are stored in history"
                ));
            }
        }
        Some(parts)
    });

    let mut collect = Vec::new();
    for pat in &def.collect {
        let ctx = format!("collect {pat:?}");
        if !pat.starts_with('/') {
            e.push(format!("{ctx}: must be an absolute path"));
            continue;
        }
        if pat
            .rsplit_once('/')
            .is_some_and(|(dir, _)| dir.contains(['*', '?']))
        {
            e.push(format!(
                "{ctx}: wildcards are only allowed in the last path segment"
            ));
            continue;
        }
        let Some(parts) = e.take(template::parse_inline(pat).map_err(|m| format!("{ctx}: {m}")))
        else {
            continue;
        };
        check_inline_refs(&ctx, &parts, &kinds, &mut e);
        for r in template::part_refs(&parts) {
            if matches!(kinds.get(r), Some(ParamKind::Secret)) {
                e.push(format!("{ctx}: references secret parameter {r:?}"));
            }
        }
        collect.push(parts);
    }

    let timeout = opt_duration(&mut e, "timeout", &def.timeout);
    let stop_grace =
        opt_duration(&mut e, "stop_grace", &def.stop_grace).unwrap_or(Duration::from_secs(10));
    let max_output = def
        .max_output
        .as_deref()
        .and_then(|s| e.take(units::parse_size(s).map_err(|m| format!("max_output: {m}"))));
    let max_artifacts = def
        .max_artifacts
        .as_deref()
        .and_then(|s| e.take(units::parse_size(s).map_err(|m| format!("max_artifacts: {m}"))));
    if let Some(u) = &def.os_user {
        e.take(crate::account::validate(u));
    }

    // Not-yet-implemented features fail loudly rather than being silently ignored.
    for pat in &def.artifacts {
        e.take(crate::glob::validate(pat));
    }

    let params: Vec<Param> = def
        .params
        .iter()
        .map(|p| compile_param(p, &kinds, def.allow_secret_inputs, &mut e))
        .collect();

    let order = topo_order(&params).unwrap_or_else(|cycle| {
        e.push(format!(
            "parameter dependency cycle: {}",
            cycle.join(" -> ")
        ));
        Vec::new()
    });

    for n in &def.notify {
        e.take(check_events(&n.on).map_err(|m| format!("notify: {m}")));
    }
    let mut schedules = Vec::new();
    for (i, sd) in def.schedules.iter().enumerate() {
        let name = sd.name.clone().unwrap_or_else(|| (i + 1).to_string());
        let ctx = format!("schedule {name:?}");
        if schedules.iter().any(|s: &Schedule| s.name == name) {
            e.push(format!("duplicate schedule name {name:?}"));
            continue;
        }
        let when = e.take(crate::cron::When::parse(&sd.when).map_err(|m| format!("{ctx}: {m}")));
        let timezone = sd.timezone.clone().unwrap_or_else(|| "UTC".into());
        let tz =
            e.take(crate::tz::Tz::load(&timezone).map_err(|m| format!("{ctx}: time zone: {m}")));
        for k in sd.params.keys() {
            match params.iter().find(|p| &p.name == k) {
                None => e.push(format!("{ctx}: unknown parameter {k:?}")),
                Some(p) if p.kind == ParamKind::Secret => e.push(format!(
                    "{ctx}: secret parameter {k:?} can't be set in a schedule"
                )),
                Some(p) if p.kind.type_name() == "file" => e.push(format!(
                    "{ctx}: file parameter {k:?} can't be set in a schedule"
                )),
                Some(_) => {}
            }
        }
        if let (Some(when), Some(tz)) = (when, tz) {
            schedules.push(Schedule {
                name,
                when_src: sd.when.trim().to_string(),
                when,
                timezone,
                tz,
                params: sd
                    .params
                    .iter()
                    .map(|(k, v)| (k.clone(), toml_to_json(v)))
                    .collect(),
                on_missed: sd.on_missed,
                enabled: sd.enabled,
                run_as: sd.run_as.clone().unwrap_or_else(|| "schedule".into()),
            });
        }
    }

    if !e.0.is_empty() {
        return Err(e.0);
    }
    Ok(Script {
        id: id.expect("no errors means id is valid"),
        path: file.to_path_buf(),
        hash: crate::hash::hex64(crate::hash::fnv1a64(bytes)),
        name: def.name,
        description: def.description,
        tags: def.tags,
        group: def.group,
        command,
        cwd: def.cwd,
        env,
        timeout,
        stop_grace,
        max_concurrent: def.max_concurrent,
        on_limit: def.on_limit,
        concurrency_key,
        max_output,
        max_artifacts,
        os_user: def.os_user.clone(),
        retention: def.retention,
        artifacts: def.artifacts,
        interactive: def.interactive,
        collect,
        schedules,
        notify: def.notify.clone(),
        params,
        order,
    })
}

fn opt_duration(e: &mut Errs, field: &str, v: &Option<String>) -> Option<Duration> {
    v.as_deref()
        .and_then(|s| e.take(units::parse_duration(s).map_err(|m| format!("{field}: {m}"))))
}

fn valid_param_name(n: &str) -> bool {
    let mut c = n.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic())
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

fn check_element_refs(what: &str, els: &[Element], kinds: &Kinds, e: &mut Errs) {
    for el in els {
        match el {
            Element::Parts(p) => check_inline_refs(what, p, kinds, e),
            Element::Spread(n) => match kinds.get(n.as_str()) {
                None => e.push(format!("{what}: unknown parameter {n:?}")),
                Some(k) if !k.is_list() => e.push(format!(
                    "{what}: {{{n}...}} spreads a list, but parameter {n:?} ({}) is not a list",
                    k.type_name()
                )),
                _ => {}
            },
            Element::Conditional { flag, then } => {
                if !kinds.contains_key(flag.as_str()) {
                    e.push(format!("{what}: unknown parameter {flag:?}"));
                }
                check_inline_refs(what, then, kinds, e);
            }
        }
    }
}

fn check_inline_refs(what: &str, parts: &[Part], kinds: &Kinds, e: &mut Errs) {
    for n in template::part_refs(parts) {
        match kinds.get(n) {
            None => e.push(format!("{what}: unknown parameter {n:?}")),
            Some(k) if k.is_list() => e.push(format!(
                "{what}: parameter {n:?} is a list; use {{{n}...}} as a whole argv element"
            )),
            _ => {}
        }
    }
}

fn compile_param(p: &ParamDef, kinds: &Kinds, allow_secret_inputs: bool, e: &mut Errs) -> Param {
    let ctx = format!("parameter {:?}", p.name);
    let mut deps = BTreeSet::new();
    for k in p.rest.keys() {
        if k != "type" && !p.kind.keys().contains(&k.as_str()) {
            e.push(format!(
                "{ctx}: unknown key {k:?} for type {:?}",
                p.kind.type_name()
            ));
        }
    }

    let mut pattern = None;
    let bad_range = match &p.kind {
        ParamKind::Text {
            min_len: Some(a),
            max_len: Some(b),
            ..
        } => a > b,
        ParamKind::MultiChoice {
            min: Some(a),
            max: Some(b),
            ..
        } => a > b,
        ParamKind::Int {
            min: Some(a),
            max: Some(b),
        } => a > b,
        ParamKind::Float {
            min: Some(a),
            max: Some(b),
        } => a > b,
        _ => false,
    };
    if bad_range {
        e.push(format!("{ctx}: min must be <= max"));
    }
    if let ParamKind::Text {
        pattern: Some(re), ..
    } = &p.kind
    {
        pattern = e.take(regex::Regex::new(re).map_err(|m| format!("{ctx}: invalid pattern: {m}")));
    }
    if let ParamKind::File { max_size, accept } = &p.kind {
        if let Some(s) = max_size {
            e.take(units::parse_size(s).map_err(|m| format!("{ctx}: max_size: {m}")));
        }
        for a in accept {
            if !a.starts_with('.') || a.len() < 2 || a.contains(['/', '\\']) {
                e.push(format!(
                    "{ctx}: accept entries are file extensions like \".csv\" (got {a:?})"
                ));
            }
        }
        if p.default.is_some() {
            e.push(format!("{ctx}: file parameters can't have a default"));
        }
    }

    let source = p
        .kind
        .source()
        .and_then(|s| compile_source(&ctx, s, kinds, allow_secret_inputs, &mut deps, e));

    if let Some(cond) = &p.visible_if {
        for k in cond.keys() {
            if k == &p.name {
                e.push(format!("{ctx}: visible_if cannot reference itself"));
            } else if !kinds.contains_key(k.as_str()) {
                e.push(format!(
                    "{ctx}: visible_if references unknown parameter {k:?}"
                ));
            } else {
                deps.insert(k.clone());
            }
        }
    }

    let default = p.default.as_ref().and_then(|d| {
        let json = serde_json::to_value(d).ok()?;
        let v = e.take(
            params::coerce(&p.kind, &json).map_err(|m| format!("{ctx}: invalid default: {m}")),
        )?;
        e.take(
            params::check(&p.kind, pattern.as_ref(), &v)
                .map_err(|m| format!("{ctx}: invalid default: {m}")),
        )?;
        Some(v)
    });

    Param {
        name: p.name.clone(),
        kind: p.kind.clone(),
        label: p.label.clone(),
        description: p.description.clone(),
        required: p.required,
        default,
        group: p.group.clone(),
        visible_if: p.visible_if.clone(),
        source,
        pattern,
        deps,
    }
}

fn compile_source(
    ctx: &str,
    def: &SourceDef,
    kinds: &Kinds,
    allow_secret_inputs: bool,
    deps: &mut BTreeSet<String>,
    e: &mut Errs,
) -> Option<Source> {
    let table = match def {
        SourceDef::List(items) => return Some(Source::Static(static_opts(ctx, items, e))),
        SourceDef::Table(t) => t,
    };
    let set = [
        table.static_.is_some(),
        table.command.is_some(),
        table.files.is_some(),
    ];
    if set.iter().filter(|b| **b).count() != 1 {
        e.push(format!(
            "{ctx}: options must set exactly one of static, command or files"
        ));
        return None;
    }
    let what = format!("{ctx} options");
    if let Some(items) = &table.static_ {
        return Some(Source::Static(static_opts(ctx, items, e)));
    }
    if let Some(cmd) = &table.command {
        if cmd.is_empty() {
            e.push(format!("{what}: command must not be empty"));
        }
        let argv = e.take(template::parse_all(cmd).map_err(|m| format!("{what}: {m}")))?;
        check_element_refs(&what, &argv, kinds, e);
        for r in template::refs(&argv) {
            if matches!(kinds.get(r), Some(ParamKind::Secret)) && !allow_secret_inputs {
                e.push(format!(
                    "{what}: references secret parameter {r:?}; set allow_secret_inputs = true to permit this"
                ));
            }
            deps.insert(r.to_string());
        }
        let ttl = opt_duration(e, &format!("{what}: ttl"), &table.ttl).unwrap_or(Duration::ZERO);
        let timeout = opt_duration(e, &format!("{what}: timeout"), &table.timeout)
            .unwrap_or(Duration::from_secs(5));
        let max_bytes = table
            .max_bytes
            .as_deref()
            .and_then(|s| {
                e.take(units::parse_size(s).map_err(|m| format!("{what}: max_bytes: {m}")))
            })
            .unwrap_or(1 << 20);
        return Some(Source::Command {
            argv,
            ttl,
            timeout,
            max_bytes,
        });
    }
    let files = table.files.as_ref()?;
    if files.root.contains(['*', '?']) {
        e.push(format!(
            "{what}: wildcards are not allowed in files.root; use files.glob"
        ));
    }
    let root = e.take(template::parse_inline(&files.root).map_err(|m| format!("{what}: {m}")))?;
    check_inline_refs(&what, &root, kinds, e);
    deps.extend(template::part_refs(&root).map(String::from));
    let glob = files.glob.clone().unwrap_or_else(|| "*".into());
    if glob.contains('/') {
        e.push(format!("{what}: files.glob must not contain '/'"));
    }
    Some(Source::Files {
        root,
        glob,
        dirs: files.dirs,
    })
}

fn static_opts(ctx: &str, items: &[toml::Value], e: &mut Errs) -> Vec<Opt> {
    items
        .iter()
        .filter_map(|v| match v {
            toml::Value::String(s) => Some(Opt::new(s)),
            toml::Value::Integer(i) => Some(Opt::new(&i.to_string())),
            toml::Value::Table(t) => match t.get("value") {
                Some(toml::Value::String(v)) => Some(Opt {
                    value: v.clone(),
                    label: t.get("label").and_then(|l| l.as_str()).map(String::from),
                }),
                _ => {
                    e.push(format!("{ctx}: option tables need a string `value`"));
                    None
                }
            },
            other => {
                e.push(format!("{ctx}: unsupported option value {other:?}"));
                None
            }
        })
        .collect()
}

/// Kahn's algorithm, preserving declaration order among independent params.
/// On a cycle, returns the names involved.
fn topo_order(params: &[Param]) -> Result<Vec<usize>, Vec<String>> {
    let mut done = vec![false; params.len()];
    let mut order = Vec::with_capacity(params.len());
    while order.len() < params.len() {
        let ready = (0..params.len()).find(|&i| {
            !done[i]
                && params[i].deps.iter().all(|d| {
                    params
                        .iter()
                        .position(|p| &p.name == d)
                        .is_none_or(|j| done[j])
                })
        });
        let Some(next) = ready else {
            let mut cycle: Vec<String> = (0..params.len())
                .filter(|&i| !done[i])
                .map(|i| params[i].name.clone())
                .collect();
            cycle.push(cycle[0].clone());
            return Err(cycle);
        };
        done[next] = true;
        order.push(next);
    }
    Ok(order)
}

// ---------------------------------------------------------------------------
// Server config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServerConfig {
    pub listen: SocketAddr,
    pub public_url: Option<String>,
    pub data_dir: PathBuf,
    pub allowed_collect_roots: Vec<PathBuf>,
    pub auth: AuthConfig,
    pub runner: RunnerConfig,
    pub retention: RetentionConfig,
    pub metrics: MetricsConfig,
    /// Notification channels by name (DESIGN §11.2).
    pub channels: BTreeMap<String, ChannelConfig>,
    /// Server-wide notification rules.
    pub notify: Vec<NotifyRule>,
    /// Personal subscriptions (where users may send their notifications).
    pub subscriptions: SubscriptionsConfig,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:7070".parse().expect("valid"),
            public_url: None,
            data_dir: PathBuf::from("data"),
            allowed_collect_roots: Vec::new(),
            auth: AuthConfig::default(),
            runner: RunnerConfig::default(),
            retention: RetentionConfig::default(),
            metrics: MetricsConfig::default(),
            channels: BTreeMap::new(),
            notify: Vec::new(),
            subscriptions: SubscriptionsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AuthConfig {
    pub mode: AuthMode,
    /// Sessions end after this long without a request.
    #[serde(deserialize_with = "de_duration")]
    pub session_idle: Duration,
    /// Sessions end this long after login regardless of activity.
    #[serde(deserialize_with = "de_duration")]
    pub session_max: Duration,
    pub token_default_days: u32,
    pub token_max_days: u32,
    /// proxy/oidc: personal tokens stop working when their owner has not
    /// logged in interactively for this many days (DESIGN §10.3).
    pub token_inactivity_days: u32,
    pub proxy: ProxyAuthConfig,
    pub oidc: OidcConfig,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            mode: AuthMode::None,
            session_idle: Duration::from_secs(7 * 86400),
            session_max: Duration::from_secs(30 * 86400),
            token_default_days: 90,
            token_max_days: 365,
            token_inactivity_days: 30,
            proxy: ProxyAuthConfig::default(),
            oidc: OidcConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ProxyAuthConfig {
    /// Identity headers are only trusted from these peers.
    pub trusted_proxies: Vec<crate::access::Cidr>,
    pub user_header: String,
    /// Comma-separated group names.
    pub groups_header: String,
}

impl Default for ProxyAuthConfig {
    fn default() -> Self {
        Self {
            trusted_proxies: Vec::new(),
            user_header: "X-Forwarded-User".into(),
            groups_header: "X-Forwarded-Groups".into(),
        }
    }
}

/// How Cue authenticates to the IdP's token endpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenAuth {
    /// `client_secret_basic` (HTTP Basic). The OIDC default.
    #[default]
    Basic,
    /// `client_secret_post` (form fields).
    Post,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct OidcConfig {
    /// Issuer URL; discovery is `<issuer>/.well-known/openid-configuration`.
    pub issuer: String,
    pub client_id: String,
    /// Prefer `client_secret_file`; this field is for quick tests.
    pub client_secret: Option<String>,
    pub client_secret_file: Option<PathBuf>,
    pub scopes: Vec<String>,
    /// Claim used as the Cue username (falls back to `sub`).
    pub username_claim: String,
    /// Claim holding group names (array or comma-separated string). Read
    /// from the ID token, or from userinfo when the ID token lacks it.
    pub groups_claim: String,
    /// Shown on the login button: "Log in with <display_name>".
    pub display_name: String,
    pub token_auth: TokenAuth,
    /// Extra PEM CA certificates for an IdP with a private CA.
    pub ca_file: Option<PathBuf>,
    /// Allow a plain-HTTP issuer that isn't on loopback. Never in production.
    pub allow_insecure_http: bool,
    /// Where to send the browser on logout, for IdPs that don't advertise
    /// `end_session_endpoint` (Authelia 4.39: `https://auth.example.com/logout?rd=...`).
    /// Overrides discovery when set.
    pub logout_url: Option<String>,
}

impl Default for OidcConfig {
    fn default() -> Self {
        Self {
            issuer: String::new(),
            client_id: String::new(),
            client_secret: None,
            client_secret_file: None,
            scopes: ["openid", "profile", "email", "groups"]
                .map(String::from)
                .to_vec(),
            username_claim: "preferred_username".into(),
            groups_claim: "groups".into(),
            display_name: "single sign-on".into(),
            token_auth: TokenAuth::Basic,
            ca_file: None,
            allow_insecure_http: false,
            logout_url: None,
        }
    }
}

fn is_loopback_url(url: &str) -> bool {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split(['/', '?']).next().unwrap_or("");
    let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
    let host = if host.starts_with('[') {
        host.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        host.split(':').next().unwrap_or("")
    };
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

impl OidcConfig {
    /// Validate and load the client secret (relative paths resolve against
    /// the config dir).
    fn finish(&mut self, config_dir: &Path, public_url: Option<&str>) -> Result<(), String> {
        if public_url.is_none_or(str::is_empty) {
            return Err(
                "auth.mode = \"oidc\" requires public_url (the callback URL is built from it)"
                    .into(),
            );
        }
        let issuer = self.issuer.trim_end_matches('/').to_string();
        if issuer.is_empty() {
            return Err("auth.oidc.issuer is required".into());
        }
        let https = issuer.starts_with("https://");
        let http = issuer.starts_with("http://");
        if !https && !(http && (is_loopback_url(&issuer) || self.allow_insecure_http)) {
            return Err(format!(
                "auth.oidc.issuer must be an https URL (got {issuer:?}; plain http is only allowed on loopback)"
            ));
        }
        self.issuer = issuer;
        if self.client_id.is_empty() {
            return Err("auth.oidc.client_id is required".into());
        }
        if let Some(file) = &self.client_secret_file {
            let p = if file.is_absolute() {
                file.clone()
            } else {
                config_dir.join(file)
            };
            let s = std::fs::read_to_string(&p)
                .map_err(|e| format!("auth.oidc.client_secret_file {}: {e}", p.display()))?;
            self.client_secret = Some(s.trim().to_string());
        }
        if self.client_secret.as_deref().is_none_or(str::is_empty) {
            return Err("auth.oidc needs client_secret_file (or client_secret)".into());
        }
        if let Some(ca) = &self.ca_file
            && !ca.is_absolute()
        {
            self.ca_file = Some(config_dir.join(ca));
        }
        if !self.scopes.iter().any(|s| s == "openid") {
            self.scopes.insert(0, "openid".into());
        }
        Ok(())
    }
}

impl ServerConfig {
    /// The OIDC redirect URI registered with the IdP.
    pub fn oidc_redirect_uri(&self) -> Option<String> {
        self.public_url
            .as_deref()
            .map(|u| format!("{}/api/v1/auth/oidc/callback", u.trim_end_matches('/')))
    }
}

fn de_duration<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
    let s = String::deserialize(d)?;
    units::parse_duration(&s).map_err(serde::de::Error::custom)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// Everyone is an anonymous admin; loopback binds only.
    #[default]
    None,
    /// Users with passwords in the database (`cue user add`).
    Local,
    /// Trust identity headers from a reverse proxy (oauth2-proxy, Authelia).
    Proxy,
    /// OpenID Connect login (Keycloak, Authelia, Authentik, ...). Needs the
    /// `oidc` cargo feature at runtime.
    Oidc,
}

impl AuthMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthMode::None => "none",
            AuthMode::Local => "local",
            AuthMode::Proxy => "proxy",
            AuthMode::Oidc => "oidc",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RunnerConfig {
    pub max_concurrent: u32,
    /// Output limit for scripts that don't set `max_output` (0: none).
    #[serde(deserialize_with = "de_size")]
    pub max_output: u64,
    /// Refuse new runs when the data dir's disk has less free (0: no check).
    #[serde(deserialize_with = "de_size")]
    pub min_free_space: u64,
    /// Artifact size limit per run for scripts without `max_artifacts` (0: none).
    #[serde(deserialize_with = "de_size")]
    pub max_artifacts: u64,
    /// Unix user for scripts without `os_user` (none: Cue's own user).
    pub os_user: Option<String>,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            max_concurrent: 16,
            max_output: 100 << 20,
            min_free_space: 1 << 30,
            max_artifacts: 1 << 30,
            os_user: None,
        }
    }
}

fn de_size<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    let s = String::deserialize(d)?;
    units::parse_size(&s).map_err(serde::de::Error::custom)
}

/// Where users may point personal notification subscriptions. Users
/// choose the URL, so this list is what stops them making the server call
/// internal addresses. Prefixes must end with `/`; an empty list disables
/// subscriptions.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SubscriptionsConfig {
    pub url_prefixes: Vec<String>,
}

impl Default for SubscriptionsConfig {
    fn default() -> Self {
        Self {
            url_prefixes: vec!["https://ntfy.sh/".into()],
        }
    }
}

impl SubscriptionsConfig {
    pub fn allows(&self, url: &str) -> bool {
        !url.contains(char::is_whitespace)
            && self
                .url_prefixes
                .iter()
                .any(|p| url.starts_with(p.as_str()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    /// JSON POST signed with HMAC-SHA256 (`X-Cue-Signature: sha256=...`).
    Webhook,
    /// ntfy.sh or a self-hosted ntfy topic URL.
    Ntfy,
    /// An Apprise API endpoint (email, Slack, Matrix, ...).
    Apprise,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelConfig {
    #[serde(rename = "type")]
    pub kind: ChannelKind,
    pub url: String,
    /// webhook: the HMAC key; ntfy/apprise: sent as a bearer token.
    pub secret_file: Option<PathBuf>,
    #[serde(skip)]
    pub secret: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotifyRule {
    pub on: Vec<String>,
    pub channel: String,
    /// Only scripts with one of these tags (empty: any).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Only these scripts (empty: any).
    #[serde(default)]
    pub scripts: Vec<String>,
}

/// Prometheus `/metrics` (DESIGN §15). Off by default.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MetricsConfig {
    pub enabled: bool,
    /// Require `Authorization: Bearer <contents>` to scrape.
    pub token_file: Option<PathBuf>,
    #[serde(skip)]
    pub token: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RetentionConfig {
    pub keep_days: u32,
    pub keep_runs: u32,
    /// Artifacts are deleted this long after a run ends; the run record stays.
    pub keep_artifacts_days: u32,
    pub audit_keep_days: u32,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            keep_days: 90,
            keep_runs: 1000,
            keep_artifacts_days: 30,
            audit_keep_days: 365,
        }
    }
}

impl ServerConfig {
    /// Load `<config_dir>/server.toml`; a missing file means defaults.
    pub fn load(config_dir: &Path) -> Result<Self, String> {
        let path = config_dir.join("server.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let cfg: Self =
                    toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
                if cfg.auth.mode == AuthMode::Proxy && cfg.auth.proxy.trusted_proxies.is_empty() {
                    return Err(format!(
                        "{}: auth.mode = \"proxy\" requires auth.proxy.trusted_proxies \
                         (otherwise anyone could send identity headers)",
                        path.display()
                    ));
                }
                if let Some(u) = &cfg.runner.os_user {
                    crate::account::validate(u)
                        .map_err(|m| format!("{}: runner.{m}", path.display()))?;
                }
                let mut cfg = cfg;
                for (name, ch) in cfg.channels.iter_mut() {
                    if !(ch.url.starts_with("https://") || ch.url.starts_with("http://")) {
                        return Err(format!(
                            "{}: channel {name:?}: url must be http(s)",
                            path.display()
                        ));
                    }
                    if let Some(file) = &ch.secret_file {
                        let p = if file.is_absolute() {
                            file.clone()
                        } else {
                            config_dir.join(file)
                        };
                        let s = std::fs::read_to_string(&p).map_err(|e| {
                            format!(
                                "{}: channel {name:?}: secret_file {}: {e}",
                                path.display(),
                                p.display()
                            )
                        })?;
                        ch.secret = Some(s.trim().to_string()).filter(|s| !s.is_empty());
                    }
                }
                for p in &cfg.subscriptions.url_prefixes {
                    let scheme_ok = p.starts_with("https://") || p.starts_with("http://");
                    let host_part = p.split_once("://").map(|(_, r)| r).unwrap_or("");
                    if !scheme_ok || !p.ends_with('/') || !host_part.contains('/') {
                        return Err(format!(
                            "{}: subscriptions.url_prefixes: {p:?} must be an http(s) URL and end with / (e.g. \"https://ntfy.sh/\")",
                            path.display()
                        ));
                    }
                }
                for (i, r) in cfg.notify.iter().enumerate() {
                    check_events(&r.on)
                        .map_err(|m| format!("{}: notify #{}: {m}", path.display(), i + 1))?;
                    if !cfg.channels.contains_key(&r.channel) {
                        return Err(format!(
                            "{}: notify #{}: unknown channel {:?}",
                            path.display(),
                            i + 1,
                            r.channel
                        ));
                    }
                }
                if let Some(file) = &cfg.metrics.token_file {
                    let p = if file.is_absolute() {
                        file.clone()
                    } else {
                        config_dir.join(file)
                    };
                    let t = std::fs::read_to_string(&p).map_err(|e| {
                        format!(
                            "{}: metrics.token_file {}: {e}",
                            path.display(),
                            p.display()
                        )
                    })?;
                    cfg.metrics.token = Some(t.trim().to_string()).filter(|t| !t.is_empty());
                }
                if cfg.auth.mode == AuthMode::Oidc {
                    cfg.auth
                        .oidc
                        .finish(config_dir, cfg.public_url.as_deref())
                        .map_err(|e| format!("{}: {e}", path.display()))?;
                }
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
