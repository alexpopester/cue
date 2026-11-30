use super::*;
use cue_core::access::{Perm, Scope};

fn store() -> Store {
    Store::open_memory().unwrap()
}

#[test]
fn users_crud() {
    let s = store();
    let id = s
        .create_user("alice", UserKind::Local, Some("Alice A"), Some("hash1"))
        .unwrap();
    assert!(
        s.create_user("alice", UserKind::Local, None, None)
            .unwrap_err()
            .to_string()
            .contains("UNIQUE"),
        "usernames are unique"
    );
    let u = s.user_by_name("alice").unwrap().unwrap();
    assert_eq!(u.id, id);
    assert_eq!(u.display_name.as_deref(), Some("Alice A"));
    assert_eq!(u.password_hash.as_deref(), Some("hash1"));
    assert!(!u.disabled);
    assert!(u.last_login_at.is_none());
    assert_eq!(s.user(id).unwrap().unwrap().username, "alice");

    assert!(s.set_password("alice", "hash2").unwrap());
    assert!(!s.set_password("nobody", "x").unwrap());
    assert!(s.set_disabled("alice", true).unwrap());
    let u = s.user_by_name("alice").unwrap().unwrap();
    assert_eq!(u.password_hash.as_deref(), Some("hash2"));
    assert!(u.disabled);

    s.record_login(id, &["ops".to_string()], 1000).unwrap();
    let u = s.user(id).unwrap().unwrap();
    assert_eq!(u.last_login_at, Some(1000));
    assert_eq!(u.groups, vec!["ops"]);

    s.create_user("bob", UserKind::Local, None, None).unwrap();
    let names: Vec<_> = s
        .list_users()
        .unwrap()
        .into_iter()
        .map(|u| u.username)
        .collect();
    assert_eq!(names, vec!["alice", "bob"]);
    // The password hash never goes over the API.
    let json = serde_json::to_value(s.user(id).unwrap().unwrap()).unwrap();
    assert!(json.get("password_hash").is_none());
}

#[test]
fn external_users_are_upserted() {
    let s = store();
    let a = s
        .upsert_external_user("carol", UserKind::Proxy, &["dev".into()], 10)
        .unwrap();
    let b = s
        .upsert_external_user("carol", UserKind::Proxy, &["ops".into()], 20)
        .unwrap();
    assert_eq!(a.id, b.id);
    assert_eq!(b.groups, vec!["ops"]);
    assert_eq!(b.last_login_at, Some(20));
    assert_eq!(b.kind, UserKind::Proxy);
}

fn session(user_id: i64, hash: &str, now: i64) -> SessionRow {
    SessionRow {
        id_hash: hash.into(),
        public_id: hash[..8].into(),
        user_id,
        csrf: format!("csrf-{hash}"),
        created_at: now,
        last_seen_at: now,
        expires_at: now + 100,
        ip: Some("127.0.0.1".into()),
        user_agent: None,
        id_token: None,
    }
}

#[test]
fn sessions_lifecycle() {
    let s = store();
    let uid = s.create_user("alice", UserKind::Local, None, None).unwrap();
    s.create_session(&session(uid, "aaaaaaaaaaaa", 1000))
        .unwrap();
    s.create_session(&session(uid, "bbbbbbbbbbbb", 1000))
        .unwrap();

    let got = s.session("aaaaaaaaaaaa").unwrap().unwrap();
    assert_eq!(got.user_id, uid);
    assert_eq!(got.csrf, "csrf-aaaaaaaaaaaa");
    assert!(s.session("zzz").unwrap().is_none());

    s.touch_session("aaaaaaaaaaaa", 1050, 1150).unwrap();
    let got = s.session("aaaaaaaaaaaa").unwrap().unwrap();
    assert_eq!((got.last_seen_at, got.expires_at), (1050, 1150));

    assert_eq!(s.sessions_for(uid).unwrap().len(), 2);
    assert!(s.delete_session_public(uid, "bbbbbbbb").unwrap());
    assert!(
        !s.delete_session_public(uid + 1, "aaaaaaaa").unwrap(),
        "only the owner's"
    );
    s.delete_session("aaaaaaaaaaaa").unwrap();
    assert!(s.sessions_for(uid).unwrap().is_empty());

    s.create_session(&session(uid, "cccccccccccc", 1000))
        .unwrap();
    assert_eq!(s.delete_expired_sessions(2000).unwrap(), 1);
    // Disabling a user ends their sessions.
    s.create_session(&session(uid, "dddddddddddd", 5000))
        .unwrap();
    s.delete_sessions_for(uid).unwrap();
    assert!(s.session("dddddddddddd").unwrap().is_none());
}

fn token(id: &str, owner: Option<i64>, scope: Option<Scope>) -> TokenRow {
    TokenRow {
        id: id.into(),
        kind: if owner.is_some() {
            TokenKind::Personal
        } else {
            TokenKind::Service
        },
        owner_id: owner,
        owner: None,
        name: format!("token {id}"),
        hash: format!("hash-{id}"),
        scope,
        created_at: 1,
        expires_at: Some(1000),
        last_used_at: None,
        revoked_at: None,
    }
}

#[test]
fn tokens_lifecycle() {
    let s = store();
    let uid = s.create_user("alice", UserKind::Local, None, None).unwrap();
    s.create_token(&token("p1", Some(uid), None)).unwrap();
    let scope = Scope {
        scripts: vec!["deploy".into()],
        tags: vec![],
        permissions: vec![Perm::Run, Perm::View],
    };
    s.create_token(&token("s1", None, Some(scope.clone())))
        .unwrap();

    let p = s.token_by_hash("hash-p1").unwrap().unwrap();
    assert_eq!(p.owner_id, Some(uid));
    assert_eq!(p.owner.as_deref(), Some("alice"));
    assert_eq!(p.kind, TokenKind::Personal);
    let sv = s.token_by_hash("hash-s1").unwrap().unwrap();
    assert_eq!(sv.scope, Some(scope));
    assert!(s.token_by_hash("nope").unwrap().is_none());

    assert_eq!(s.tokens(Some(uid)).unwrap().len(), 1);
    assert_eq!(s.tokens(None).unwrap().len(), 2);

    s.touch_token("p1", 55).unwrap();
    assert_eq!(
        s.token_by_hash("hash-p1").unwrap().unwrap().last_used_at,
        Some(55)
    );

    assert!(
        !s.revoke_token("p1", Some(uid + 1), 60).unwrap(),
        "not yours"
    );
    assert!(s.revoke_token("p1", Some(uid), 60).unwrap());
    assert!(
        !s.revoke_token("p1", Some(uid), 61).unwrap(),
        "already revoked"
    );
    assert_eq!(
        s.token_by_hash("hash-p1").unwrap().unwrap().revoked_at,
        Some(60)
    );
    assert!(s.revoke_token("s1", None, 70).unwrap(), "admins revoke any");
    // Hashes never go over the API.
    let json = serde_json::to_value(s.token_by_hash("hash-s1").unwrap().unwrap()).unwrap();
    assert!(json.get("hash").is_none());
}

#[test]
fn audit_log() {
    let s = store();
    s.audit(
        10,
        "alice",
        "login",
        None,
        serde_json::json!({"ip": "1.2.3.4"}),
    )
    .unwrap();
    s.audit(
        20,
        "alice",
        "run.create",
        Some("01ABC"),
        serde_json::json!({}),
    )
    .unwrap();
    s.audit(30, "bob", "login.failed", None, serde_json::json!({}))
        .unwrap();
    let page = s.list_audit(2, None).unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].action, "login.failed", "newest first");
    let rest = s.list_audit(2, page.next_cursor.as_deref()).unwrap();
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.items[0].action, "login");
    assert_eq!(rest.items[0].detail["ip"], "1.2.3.4");
    assert!(rest.next_cursor.is_none());
}

#[test]
fn display_name_sync() {
    let s = store();
    let id = s.create_user("kate", UserKind::Oidc, None, None).unwrap();
    s.set_display_name(id, Some("Kate K")).unwrap();
    assert_eq!(
        s.user(id).unwrap().unwrap().display_name.as_deref(),
        Some("Kate K")
    );
}

#[test]
fn sessions_keep_the_oidc_id_token() {
    let s = store();
    let uid = s.create_user("kate", UserKind::Oidc, None, None).unwrap();
    let mut row = session(uid, "eeeeeeeeeeee", 1000);
    row.id_token = Some("a.b.c".into());
    s.create_session(&row).unwrap();
    assert_eq!(
        s.session("eeeeeeeeeeee")
            .unwrap()
            .unwrap()
            .id_token
            .as_deref(),
        Some("a.b.c")
    );
    let json = serde_json::to_value(s.session("eeeeeeeeeeee").unwrap().unwrap()).unwrap();
    assert!(json.get("id_token").is_none(), "never sent to clients");
}
