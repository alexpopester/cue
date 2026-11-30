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
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub collect: Vec<String>,
    #[serde(default)]
    pub allow_secret_inputs: bool,
    #[serde(default)]
    pub params: Vec<ParamDef>,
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
    File,
}

impl ParamKind {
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
            Self::File => "file",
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

    let timeout = opt_duration(&mut e, "timeout", &def.timeout);
    let stop_grace =
        opt_duration(&mut e, "stop_grace", &def.stop_grace).unwrap_or(Duration::from_secs(10));
    let max_output = def
        .max_output
        .as_deref()
        .and_then(|s| e.take(units::parse_size(s).map_err(|m| format!("max_output: {m}"))));

    // Not-yet-implemented features fail loudly rather than being silently ignored.
    if def.interactive {
        e.push("interactive (PTY) mode is not implemented yet");
    }
    for pat in def.collect.iter().chain(&def.artifacts) {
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
    if p.kind == ParamKind::File {
        e.push(format!(
            "{ctx}: file upload parameters are not implemented yet"
        ));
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
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self { max_concurrent: 16 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RetentionConfig {
    pub keep_days: u32,
    pub keep_runs: u32,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            keep_days: 90,
            keep_runs: 1000,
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
                let mut cfg = cfg;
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
