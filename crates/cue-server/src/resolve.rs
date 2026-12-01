//! Form resolution (DESIGN §6.3–§6.4): walks params in dependency order,
//! computes visibility, options (static / command / files), effective
//! values and errors. Stateless apart from an options cache.
//!
//! v1 runs command sources in the server process (as the server's OS user)
//! with a timeout and an output cap; moving them behind the runner protocol
//! is a later step.

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use cue_core::config::{ParamKind, Script, Source};
use cue_core::params::{self, Opt, Value};
use cue_core::template::{self, RenderValue};
use serde::Serialize;
use tokio::io::AsyncReadExt;

pub const SECRET_MARKER: &str = "••••";

#[derive(Debug, Clone, Serialize, Default)]
pub struct FieldState {
    pub visible: bool,
    pub required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<Opt>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Resolution {
    pub fields: BTreeMap<String, FieldState>,
    /// Field name -> message, for visible fields only.
    pub errors: BTreeMap<String, String>,
    /// Command line with secrets masked.
    pub preview: Vec<String>,
    /// Effective values of visible params (secrets included; never serialized).
    #[serde(skip)]
    pub values: BTreeMap<String, Value>,
}

type CacheKey = (String, String, String, Vec<String>);

#[derive(Default)]
pub struct Resolver {
    cache: Mutex<HashMap<CacheKey, (Instant, Vec<Opt>)>>,
    /// `[runner] os_user`: option commands run as the script's user too.
    default_os_user: Option<String>,
}

fn render_values(values: &BTreeMap<String, Value>) -> BTreeMap<String, RenderValue> {
    values
        .iter()
        .map(|(k, v)| (k.clone(), v.render()))
        .collect()
}

impl Resolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_os_user(mut self, os_user: Option<String>) -> Self {
        self.default_os_user = os_user;
        self
    }

    pub async fn resolve(
        &self,
        script: &Script,
        input: &serde_json::Map<String, serde_json::Value>,
    ) -> Resolution {
        let mut fields = BTreeMap::new();
        let mut errors = BTreeMap::new();
        let mut values: BTreeMap<String, Value> = BTreeMap::new();

        for &i in &script.order {
            let p = &script.params[i];
            let mut f = FieldState {
                required: p.required,
                ..Default::default()
            };
            if !params::visible(p.visible_if.as_ref(), &values) {
                fields.insert(p.name.clone(), f);
                continue;
            }
            f.visible = true;

            if let Some(src) = &p.source {
                match self.options(script, &p.name, src, &values).await {
                    Ok(o) => f.options = Some(o),
                    Err(e) => f.error = Some(e),
                }
            }

            let raw = input.get(&p.name).unwrap_or(&serde_json::Value::Null);
            let mut value = match params::coerce_opt(&p.kind, raw) {
                Ok(v) => v.or_else(|| p.default.clone()),
                Err(e) => {
                    f.error.get_or_insert(e);
                    None
                }
            };
            if value.is_none() && p.kind == ParamKind::Bool {
                value = Some(Value::Bool(false));
            }
            match &value {
                None if p.required && f.error.is_none() => f.error = Some("required".into()),
                Some(v) => {
                    let mut check = params::check(&p.kind, p.pattern.as_ref(), v);
                    if check.is_ok()
                        && let Some(opts) = &f.options
                    {
                        let custom = matches!(
                            p.kind,
                            ParamKind::Choice {
                                allow_custom: true,
                                ..
                            }
                        );
                        check = params::check_options(v, opts, custom);
                    }
                    if let Err(e) = check {
                        f.error.get_or_insert(e);
                    }
                    values.insert(p.name.clone(), v.clone());
                }
                None => {}
            }
            f.value = if p.kind == ParamKind::Secret {
                None
            } else {
                value
            };
            if let Some(e) = &f.error {
                errors.insert(p.name.clone(), e.clone());
            }
            fields.insert(p.name.clone(), f);
        }

        let preview = template::render_argv(
            &script.command,
            &render_values(&mask_secrets(script, &values)),
        )
        .unwrap_or_default();
        Resolution {
            fields,
            errors,
            preview,
            values,
        }
    }

    async fn options(
        &self,
        script: &Script,
        param: &str,
        src: &Source,
        values: &BTreeMap<String, Value>,
    ) -> Result<Vec<Opt>, String> {
        match src {
            Source::Static(o) => Ok(o.clone()),
            Source::Files { root, glob, dirs } => {
                let root = template::render_string(root, &render_values(values))?;
                list_files(&root, glob, *dirs)
            }
            Source::Command {
                argv,
                ttl,
                timeout,
                max_bytes,
            } => {
                let argv = template::render_argv(argv, &render_values(values))?;
                let key = (
                    script.id.to_string(),
                    script.hash.clone(),
                    param.to_string(),
                    argv.clone(),
                );
                if !ttl.is_zero() {
                    let cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some((at, opts)) = cache.get(&key)
                        && at.elapsed() < *ttl
                    {
                        return Ok(opts.clone());
                    }
                }
                let account = crate::runner::os_account(script, self.default_os_user.as_deref())?;
                let opts = run_source(
                    &argv,
                    script.cwd.as_deref(),
                    account.as_ref(),
                    *timeout,
                    *max_bytes,
                )
                .await?;
                if !ttl.is_zero() {
                    let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
                    cache.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(3600));
                    cache.insert(key, (Instant::now(), opts.clone()));
                }
                Ok(opts)
            }
        }
    }
}

fn mask_secrets(script: &Script, values: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    values
        .iter()
        .map(|(k, v)| {
            let secret = script.param(k).is_some_and(|p| p.kind == ParamKind::Secret);
            (
                k.clone(),
                if secret {
                    Value::Str(SECRET_MARKER.into())
                } else {
                    v.clone()
                },
            )
        })
        .collect()
}

async fn run_source(
    argv: &[String],
    cwd: Option<&std::path::Path>,
    account: Option<&cue_core::account::Account>,
    timeout: Duration,
    max_bytes: u64,
) -> Result<Vec<Opt>, String> {
    let mut cmd = tokio::process::Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .env_clear()
        .envs(cue_core::spec::inherited_env());
    if let Some(a) = account {
        cmd.env("HOME", &a.home)
            .env("USER", &a.name)
            .env("LOGNAME", &a.name);
        if crate::runner::switches_user(a) {
            cmd.uid(a.uid).gid(a.gid);
        }
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(c) = cwd {
        cmd.current_dir(c);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to run {:?}: {e}", argv[0]))?;
    let mut stdout = child.stdout.take().expect("piped");
    let mut stderr = child.stderr.take().expect("piped");
    let work = async {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut out_lim = (&mut stdout).take(max_bytes + 1);
        let mut err_lim = (&mut stderr).take(64 * 1024);
        let (r1, r2) = tokio::join!(out_lim.read_to_end(&mut out), err_lim.read_to_end(&mut err));
        r1.map_err(|e| e.to_string())?;
        r2.map_err(|e| e.to_string())?;
        let status = child.wait().await.map_err(|e| e.to_string())?;
        Ok::<_, String>((status, out, err))
    };
    let (status, out, err) = tokio::time::timeout(timeout, work)
        .await
        .map_err(|_| format!("options command timed out after {}ms", timeout.as_millis()))??;
    if out.len() as u64 > max_bytes {
        return Err(format!(
            "options command produced more than {max_bytes} bytes"
        ));
    }
    if !status.success() {
        let msg = String::from_utf8_lossy(&err);
        let first = msg.lines().next().unwrap_or("").trim();
        return Err(format!("options command failed ({status}): {first}"));
    }
    parse_options(&String::from_utf8_lossy(&out))
}

/// One value per line, or a JSON array of strings / `{value, label}` objects.
pub fn parse_options(out: &str) -> Result<Vec<Opt>, String> {
    let trimmed = out.trim();
    if trimmed.starts_with('[') {
        let items: Vec<serde_json::Value> = serde_json::from_str(trimmed)
            .map_err(|e| format!("options command printed invalid JSON: {e}"))?;
        return items
            .into_iter()
            .map(|i| match i {
                serde_json::Value::String(s) => Ok(Opt::new(&s)),
                serde_json::Value::Object(o) => match o.get("value").and_then(|v| v.as_str()) {
                    Some(v) => Ok(Opt {
                        value: v.into(),
                        label: o.get("label").and_then(|l| l.as_str()).map(String::from),
                    }),
                    None => Err("JSON options need a string \"value\"".to_string()),
                },
                other => Err(format!("unsupported JSON option {other}")),
            })
            .collect();
    }
    Ok(trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(Opt::new)
        .collect())
}

fn list_files(root: &str, glob: &str, dirs: bool) -> Result<Vec<Opt>, String> {
    let entries = std::fs::read_dir(root).map_err(|e| format!("cannot list {root}: {e}"))?;
    let mut out: Vec<Opt> = entries
        .flatten()
        .filter(|e| {
            e.file_type()
                .is_ok_and(|t| if dirs { t.is_dir() } else { t.is_file() })
        })
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (cue_core::glob::matches(glob, &name) && !name.starts_with('.')).then(|| Opt {
                value: e.path().to_string_lossy().into_owned(),
                label: Some(name),
            })
        })
        .collect();
    out.sort_by(|a, b| a.label.cmp(&b.label));
    Ok(out)
}

/// Everything needed to launch a run from resolved values.
#[derive(Debug)]
pub struct Launch {
    pub argv: Vec<String>,
    pub display_argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub mask: Vec<String>,
    pub display_params: serde_json::Value,
    pub params_json: serde_json::Value,
    pub concurrency_key: Option<String>,
    /// Rendered `collect` globs (absolute; checked against the roots at exit).
    pub collect: Vec<String>,
    /// Use this run id (the caller rendered paths inside its run dir).
    pub run_id: Option<cue_core::ids::RunId>,
    /// Uploaded files to move into `inputs/`: (source, file name).
    pub inputs: Vec<(std::path::PathBuf, String)>,
}

pub fn render_launch(script: &Script, values: &BTreeMap<String, Value>) -> Result<Launch, String> {
    let rv = render_values(values);
    let masked = mask_secrets(script, values);
    let argv = template::render_argv(&script.command, &rv)?;
    let display_argv = template::render_argv(&script.command, &render_values(&masked))?;
    let mut env = BTreeMap::new();
    for (k, parts) in &script.env {
        env.insert(k.clone(), template::render_string(parts, &rv)?);
    }
    let mask = values
        .iter()
        .filter(|(k, _)| script.param(k).is_some_and(|p| p.kind == ParamKind::Secret))
        .filter_map(|(_, v)| match v {
            Value::Str(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        })
        .collect();
    let to_json = |m: &BTreeMap<String, Value>| {
        serde_json::Value::Object(m.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())
    };
    let concurrency_key = script
        .concurrency_key
        .as_ref()
        .map(|k| template::render_string(k, &rv))
        .transpose()?;
    Ok(Launch {
        collect: script
            .collect
            .iter()
            .map(|c| template::render_string(c, &rv))
            .collect::<Result<_, _>>()?,
        argv,
        display_argv,
        env,
        mask,
        display_params: to_json(&masked),
        params_json: to_json(values),
        concurrency_key,
        run_id: None,
        inputs: Vec::new(),
    })
}

#[cfg(test)]
#[path = "resolve_tests.rs"]
mod tests;
