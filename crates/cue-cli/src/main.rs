//! The `cue` binary: server, config validation and the hidden supervisor.

mod admin;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use lexopt::ValueExt;

const HELP: &str = "\
cue — a web UI and API for your scripts

USAGE:
    cue serve    [--config DIR] [--listen ADDR] [--log-format text|json] [--debug]
    cue validate [--config DIR] [--json]
    cue user  add|passwd|disable|enable|list ...   (see `cue user help`)
    cue token create|list|revoke ...              (see `cue token help`)
    cue backup <file> [--config DIR]               (a consistent copy of the database, safe while running)
    cue --version

OPTIONS:
    --config DIR    Config directory with server.toml and scripts/ [env: CUE_CONFIG, default: /etc/cue]
    --listen ADDR   Override server.toml `listen` (e.g. 127.0.0.1:7070) [env: CUE_LISTEN]
    --log-format F  `text` (default) or `json`: one JSON object per line [env: CUE_LOG_FORMAT]
    --debug         Log more
";

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

struct Common {
    config: PathBuf,
    listen: Option<SocketAddr>,
    json: bool,
    debug: bool,
    help: bool,
    log_format: cue_server::log::Format,
}

fn parse_common(parser: &mut lexopt::Parser) -> Result<Common, String> {
    use lexopt::Arg::Long;
    let mut c = Common {
        config: std::env::var_os("CUE_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| "/etc/cue".into()),
        listen: None,
        json: false,
        debug: false,
        help: false,
        log_format: cue_server::log::Format::Text,
    };
    if let Ok(f) = std::env::var("CUE_LOG_FORMAT") {
        c.log_format = f.parse().map_err(|e| format!("CUE_LOG_FORMAT: {e}"))?;
    }
    if let Ok(l) = std::env::var("CUE_LISTEN") {
        c.listen = Some(l.parse().map_err(|e| format!("CUE_LISTEN: {e}"))?);
    }
    while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
        match arg {
            Long("config") => c.config = parser.value().map_err(|e| e.to_string())?.into(),
            Long("listen") => {
                let v: String = parser
                    .value()
                    .map_err(|e| e.to_string())?
                    .string()
                    .map_err(|e| e.to_string())?;
                c.listen = Some(v.parse().map_err(|e| format!("--listen: {e}"))?);
            }
            Long("json") => c.json = true,
            Long("debug") => c.debug = true,
            Long("log-format") => {
                let v: String = parser
                    .value()
                    .map_err(|e| e.to_string())?
                    .string()
                    .map_err(|e| e.to_string())?;
                c.log_format = v.parse()?;
            }
            Long("help") | lexopt::Arg::Short('h') => c.help = true,
            other => return Err(other.unexpected().to_string()),
        }
    }
    Ok(c)
}

fn run() -> Result<ExitCode, String> {
    let mut parser = lexopt::Parser::from_env();
    let sub = match parser.next().map_err(|e| e.to_string())? {
        Some(lexopt::Arg::Value(v)) => v.string().map_err(|e| e.to_string())?,
        Some(lexopt::Arg::Long("version")) | Some(lexopt::Arg::Short('V')) => {
            println!("cue {}", env!("CARGO_PKG_VERSION"));
            return Ok(ExitCode::SUCCESS);
        }
        Some(lexopt::Arg::Long("help")) | Some(lexopt::Arg::Short('h')) | None => {
            print!("{HELP}");
            return Ok(ExitCode::SUCCESS);
        }
        Some(other) => return Err(other.unexpected().to_string()),
    };
    match sub.as_str() {
        "serve" => {
            let c = parse_common(&mut parser)?;
            if c.help {
                print!("{HELP}");
                return Ok(ExitCode::SUCCESS);
            }
            cue_server::log::set_debug(c.debug);
            cue_server::log::set_format(c.log_format);
            let exe =
                std::env::current_exe().map_err(|e| format!("cannot locate own binary: {e}"))?;
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            rt.block_on(cue_server::serve(cue_server::ServeOptions {
                config_dir: c.config,
                listen: c.listen,
                supervisor_exe: exe,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        "validate" => {
            let c = parse_common(&mut parser)?;
            if c.help {
                print!("{HELP}");
                return Ok(ExitCode::SUCCESS);
            }
            validate(c)
        }
        "user" => admin::user(&mut parser).map(|()| ExitCode::SUCCESS),
        "token" => admin::token(&mut parser).map(|()| ExitCode::SUCCESS),
        "backup" => admin::backup(&mut parser).map(|()| ExitCode::SUCCESS),
        "supervise" => {
            let dir: PathBuf = parser.value().map_err(|e| e.to_string())?.into();
            cue_supervisor::run(&dir, cue_supervisor::Options { detach: true })?;
            Ok(ExitCode::SUCCESS)
        }
        // Internal: run argv with stdin (a PTY) as its controlling terminal.
        "pty-exec" => pty_exec(&mut parser),
        "help" => {
            print!("{HELP}");
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown command {other:?}\n\n{HELP}")),
    }
}

fn validate(c: Common) -> Result<ExitCode, String> {
    let server = cue_core::config::ServerConfig::load(&c.config);
    let loaded = cue_core::config::load_scripts(&c.config);
    let mut errors: Vec<(String, String)> = loaded
        .errors
        .iter()
        .map(|e| (e.file.display().to_string(), e.message.clone()))
        .collect();
    if let Err(e) = cue_core::access::AccessConfig::load(&c.config) {
        errors.push((c.config.join("access.toml").display().to_string(), e));
    }
    if let Err(e) = &server {
        errors.push((
            c.config.join("server.toml").display().to_string(),
            e.clone(),
        ));
    }
    if c.json {
        let out = serde_json::json!({
            "scripts": loaded.scripts.keys().collect::<Vec<_>>(),
            "errors": errors.iter().map(|(f, m)| serde_json::json!({"file": f, "message": m})).collect::<Vec<_>>(),
        });
        println!("{out}");
    } else {
        for (file, msg) in &errors {
            eprintln!("{file}: {msg}");
        }
        eprintln!(
            "{} script(s) OK, {} error(s)",
            loaded.scripts.len(),
            errors.len()
        );
    }
    Ok(if errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// `cue pty-exec -- argv...`: become a session leader, take stdin (the PTY
/// slave the supervisor gave us) as the controlling terminal, then exec the
/// script. This is what makes Ctrl-C, job control and /dev/tty work, without
/// any `unsafe` pre-exec code in the supervisor.
fn pty_exec(parser: &mut lexopt::Parser) -> Result<ExitCode, String> {
    use std::os::unix::process::CommandExt;
    let argv: Vec<std::ffi::OsString> = parser
        .raw_args()
        .map_err(|e| e.to_string())?
        .skip_while(|a| a == "--")
        .collect();
    let Some((program, args)) = argv.split_first() else {
        return Err("pty-exec: no command".into());
    };
    rustix::process::setsid().map_err(|e| format!("pty-exec: setsid: {e}"))?;
    rustix::process::ioctl_tiocsctty(std::io::stdin())
        .map_err(|e| format!("pty-exec: set controlling terminal: {e}"))?;
    let err = std::process::Command::new(program).args(args).exec();
    Err(format!("pty-exec: {}: {err}", program.to_string_lossy()))
}
