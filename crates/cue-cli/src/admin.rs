//! `cue user ...` and `cue token ...`: local user and API token management.
//! These open the database directly, so they work with the server stopped.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use cue_core::access::{Perm, Scope};
use cue_server::secret;
use cue_server::store::{Store, TokenKind, TokenRow, UserKind};
use lexopt::Arg::{Long, Short, Value};
use lexopt::ValueExt;

pub const HELP: &str =
    "    cue user add <name> [--display-name NAME]   (password from the terminal or stdin)
    cue user passwd <name>
    cue user disable|enable <name>
    cue user list [--json]
    cue token create --user <name> --name <label> [--days N]
    cue token create --service --name <label> --perms view,run [--scripts a,b] [--tags t] [--days N]
    cue token list [--json]
    cue token revoke <id>
";

const MIN_PASSWORD: usize = 8;

struct Args {
    config: PathBuf,
    positional: Vec<String>,
    display_name: Option<String>,
    user: Option<String>,
    service: bool,
    name: Option<String>,
    days: Option<u32>,
    perms: Vec<String>,
    scripts: Vec<String>,
    tags: Vec<String>,
    json: bool,
    help: bool,
}

fn list(s: String) -> Vec<String> {
    s.split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

fn parse(parser: &mut lexopt::Parser) -> Result<Args, String> {
    let e = |e: lexopt::Error| e.to_string();
    let mut a = Args {
        config: std::env::var_os("CUE_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| "/etc/cue".into()),
        positional: Vec::new(),
        display_name: None,
        user: None,
        service: false,
        name: None,
        days: None,
        perms: Vec::new(),
        scripts: Vec::new(),
        tags: Vec::new(),
        json: false,
        help: false,
    };
    while let Some(arg) = parser.next().map_err(e)? {
        match arg {
            Long("config") => a.config = parser.value().map_err(e)?.into(),
            Long("display-name") => {
                a.display_name = Some(parser.value().map_err(e)?.string().map_err(e)?)
            }
            Long("user") => a.user = Some(parser.value().map_err(e)?.string().map_err(e)?),
            Long("service") => a.service = true,
            Long("name") => a.name = Some(parser.value().map_err(e)?.string().map_err(e)?),
            Long("days") => a.days = Some(parser.value().map_err(e)?.parse().map_err(e)?),
            Long("perms") => a.perms = list(parser.value().map_err(e)?.string().map_err(e)?),
            Long("scripts") => a.scripts = list(parser.value().map_err(e)?.string().map_err(e)?),
            Long("tags") => a.tags = list(parser.value().map_err(e)?.string().map_err(e)?),
            Long("json") => a.json = true,
            Long("help") | Short('h') => a.help = true,
            Value(v) => a.positional.push(v.string().map_err(e)?),
            other => return Err(other.unexpected().to_string()),
        }
    }
    Ok(a)
}

fn store(a: &Args) -> Result<Store, String> {
    cue_server::open_store(&a.config)
}

fn arg<'a>(a: &'a Args, i: usize, what: &str) -> Result<&'a str, String> {
    a.positional
        .get(i)
        .map(String::as_str)
        .ok_or_else(|| format!("missing {what}\n\nUSAGE:\n{HELP}"))
}

/// Read a password: prompt with echo off on a terminal, else one stdin line.
fn read_password(confirm: bool) -> Result<String, String> {
    let stdin = std::io::stdin();
    let tty = rustix::termios::isatty(&stdin);
    let read_line = |prompt: &str| -> Result<String, String> {
        if tty {
            eprint!("{prompt}");
            let _ = std::io::stderr().flush();
        }
        let saved = if tty {
            let t = rustix::termios::tcgetattr(&stdin).map_err(|e| e.to_string())?;
            let mut quiet = t.clone();
            quiet.local_modes.remove(rustix::termios::LocalModes::ECHO);
            rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &quiet)
                .map_err(|e| e.to_string())?;
            Some(t)
        } else {
            None
        };
        let mut line = String::new();
        let res = stdin.lock().read_line(&mut line);
        if let Some(t) = saved {
            let _ = rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &t);
            eprintln!();
        }
        res.map_err(|e| e.to_string())?;
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    };
    let pw = read_line("Password: ")?;
    if pw.chars().count() < MIN_PASSWORD {
        return Err(format!(
            "password must be at least {MIN_PASSWORD} characters"
        ));
    }
    if confirm && tty && read_line("Repeat password: ")? != pw {
        return Err("passwords do not match".into());
    }
    Ok(pw)
}

fn audit(s: &Store, action: &str, target: &str) {
    let _ = s.audit(
        cue_core::now_ms(),
        "cli",
        action,
        Some(target),
        serde_json::json!({}),
    );
}

fn fmt_time(ms: Option<i64>) -> String {
    ms.map(cue_server::log::rfc3339)
        .unwrap_or_else(|| "-".into())
}

pub fn user(parser: &mut lexopt::Parser) -> Result<(), String> {
    let a = parse(parser)?;
    if a.help || a.positional.first().is_some_and(|c| c == "help") {
        print!("USAGE:\n{HELP}");
        return Ok(());
    }
    let cmd = arg(&a, 0, "user subcommand")?;
    let s = store(&a)?;
    let db = |e: rusqlite_error::E| e.to_string();
    match cmd {
        "add" => {
            let name = arg(&a, 1, "username")?;
            validate_username(name)?;
            if s.user_by_name(name).map_err(db)?.is_some() {
                return Err(format!("user {name:?} already exists"));
            }
            let hash = secret::hash_password(&read_password(true)?)?;
            s.create_user(
                name,
                UserKind::Local,
                a.display_name.as_deref(),
                Some(&hash),
            )
            .map_err(db)?;
            audit(&s, "user.add", name);
            eprintln!("created user {name}");
        }
        "passwd" => {
            let name = arg(&a, 1, "username")?;
            let hash = secret::hash_password(&read_password(true)?)?;
            if !s.set_password(name, &hash).map_err(db)? {
                return Err(format!("no user {name:?}"));
            }
            audit(&s, "user.passwd", name);
            eprintln!("password changed for {name}");
        }
        "disable" | "enable" => {
            let name = arg(&a, 1, "username")?;
            let disable = cmd == "disable";
            let user = s
                .user_by_name(name)
                .map_err(db)?
                .ok_or_else(|| format!("no user {name:?}"))?;
            s.set_disabled(name, disable).map_err(db)?;
            if disable {
                s.delete_sessions_for(user.id).map_err(db)?;
            }
            audit(&s, &format!("user.{cmd}"), name);
            eprintln!("{cmd}d {name}");
        }
        "list" => {
            let users = s.list_users().map_err(db)?;
            if a.json {
                println!(
                    "{}",
                    serde_json::to_string(&users).map_err(|e| e.to_string())?
                );
            } else {
                println!("{:<20} {:<6} {:<9} LAST LOGIN", "USER", "KIND", "STATUS");
                for u in users {
                    println!(
                        "{:<20} {:<6} {:<9} {}",
                        u.username,
                        format!("{:?}", u.kind).to_lowercase(),
                        if u.disabled { "disabled" } else { "active" },
                        fmt_time(u.last_login_at)
                    );
                }
            }
        }
        other => return Err(format!("unknown user command {other:?}\n\nUSAGE:\n{HELP}")),
    }
    Ok(())
}

fn validate_username(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'))
        && !name.starts_with("service:");
    if ok {
        Ok(())
    } else {
        Err("usernames are 1-64 characters: letters, digits, . _ - @".into())
    }
}

pub fn token(parser: &mut lexopt::Parser) -> Result<(), String> {
    let a = parse(parser)?;
    if a.help || a.positional.first().is_some_and(|c| c == "help") {
        print!("USAGE:\n{HELP}");
        return Ok(());
    }
    let cmd = arg(&a, 0, "token subcommand")?;
    let s = store(&a)?;
    let db = |e: rusqlite_error::E| e.to_string();
    match cmd {
        "create" => {
            let name = a.name.as_deref().ok_or("--name is required")?;
            let now = cue_core::now_ms();
            let days = a.days.unwrap_or(90);
            if days == 0 {
                return Err("--days must be at least 1".into());
            }
            let (kind, owner_id, scope) = match (&a.user, a.service) {
                (Some(u), false) => {
                    let user = s
                        .user_by_name(u)
                        .map_err(db)?
                        .ok_or_else(|| format!("no user {u:?}"))?;
                    (TokenKind::Personal, Some(user.id), None)
                }
                (None, true) => {
                    let permissions = a
                        .perms
                        .iter()
                        .map(|p| p.parse::<Perm>())
                        .collect::<Result<Vec<_>, _>>()?;
                    if permissions.is_empty() {
                        return Err("service tokens need --perms".into());
                    }
                    if a.scripts.is_empty() && a.tags.is_empty() {
                        return Err(
                            "service tokens need --scripts or --tags (use --scripts '*' for all)"
                                .into(),
                        );
                    }
                    let scope = Scope {
                        scripts: a.scripts.clone(),
                        tags: a.tags.clone(),
                        permissions,
                    };
                    (TokenKind::Service, None, Some(scope))
                }
                _ => return Err("pass exactly one of --user NAME or --service".into()),
            };
            let t = secret::new_api_token();
            s.create_token(&TokenRow {
                id: t.id.clone(),
                kind,
                owner_id,
                owner: None,
                name: name.to_string(),
                hash: t.hash,
                scope,
                created_at: now,
                expires_at: Some(now + i64::from(days) * 86_400_000),
                last_used_at: None,
                revoked_at: None,
            })
            .map_err(db)?;
            audit(&s, "token.create", &t.id);
            eprintln!("created token {} (shown once; store it now)", t.id);
            println!("{}", t.token);
        }
        "list" => {
            let tokens = s.tokens(None).map_err(db)?;
            if a.json {
                println!(
                    "{}",
                    serde_json::to_string(&tokens).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "{:<9} {:<9} {:<20} {:<16} {:<25} STATUS",
                    "ID", "KIND", "NAME", "OWNER", "EXPIRES"
                );
                let now = cue_core::now_ms();
                for t in tokens {
                    let status = if t.revoked_at.is_some() {
                        "revoked"
                    } else if t.expires_at.is_some_and(|e| e <= now) {
                        "expired"
                    } else {
                        "active"
                    };
                    println!(
                        "{:<9} {:<9} {:<20} {:<16} {:<25} {status}",
                        t.id,
                        format!("{:?}", t.kind).to_lowercase(),
                        t.name,
                        t.owner.as_deref().unwrap_or("-"),
                        fmt_time(t.expires_at),
                    );
                }
            }
        }
        "revoke" => {
            let id = arg(&a, 1, "token id")?;
            if !s.revoke_token(id, None, cue_core::now_ms()).map_err(db)? {
                return Err(format!("no active token {id:?}"));
            }
            audit(&s, "token.revoke", id);
            eprintln!("revoked {id}");
        }
        other => return Err(format!("unknown token command {other:?}\n\nUSAGE:\n{HELP}")),
    }
    Ok(())
}

mod rusqlite_error {
    pub type E = cue_server::store::DbError;
}

/// `cue backup <file>`: a consistent copy of the database, safe while the
/// server runs. Run directories (output, artifacts) are files: copy those
/// with the usual tools.
pub fn backup(parser: &mut lexopt::Parser) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let a = parse(parser)?;
    if a.help || a.positional.is_empty() {
        print!("USAGE:\n    cue backup <file> [--config DIR]\n");
        return if a.help {
            Ok(())
        } else {
            Err("missing backup file".into())
        };
    }
    let dest = PathBuf::from(&a.positional[0]);
    if dest.exists() {
        return Err(format!("{} already exists", dest.display()));
    }
    let s = store(&a)?;
    // Create it private first: the database holds password and token hashes.
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dest)
        .and_then(|f| f.set_permissions(std::fs::Permissions::from_mode(0o600)))
        .map_err(|e| format!("{}: {e}", dest.display()))?;
    // VACUUM INTO wants a missing or empty file; ours is empty and private.
    if let Err(e) = s.backup_to(&dest) {
        let _ = std::fs::remove_file(&dest);
        return Err(format!("backup failed: {e}"));
    }
    println!("backed up the database to {}", dest.display());
    Ok(())
}
