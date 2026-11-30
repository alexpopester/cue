//! Auth and self-service endpoints (DESIGN §12): `/auth/*`, `/me/*` and the
//! admin listings for users, tokens and the audit log.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Extension, Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use cue_core::config::AuthMode;
use serde::Deserialize;
use serde_json::{Value as J, json};

use crate::AppState;
use crate::api::{
    ApiError, ApiResult, audit, forbidden, internal, json_resp, not_found, ok, parse_body, problem,
    require_admin,
};
use crate::auth::{self, Identity, Via};
use crate::secret;
use crate::store::{TokenKind, TokenRow};

pub fn routes() -> Router<Arc<AppState>> {
    let r = Router::new()
        .route("/auth/info", get(info))
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .route("/me", get(me))
        .route("/me/tokens", get(my_tokens).post(create_token))
        .route("/me/tokens/{id}", delete(revoke_my_token))
        .route("/me/sessions", get(my_sessions))
        .route("/me/sessions/{id}", delete(revoke_my_session))
        .route(
            "/me/subscriptions",
            get(my_subscriptions).post(create_subscription),
        )
        .route("/me/subscriptions/{id}", delete(delete_subscription))
        .route("/admin/users", get(admin_users))
        .route("/admin/tokens", get(admin_tokens))
        .route("/admin/tokens/{id}", delete(admin_revoke_token))
        .route("/admin/audit", get(admin_audit));
    #[cfg(feature = "oidc")]
    let r = r
        .route("/auth/oidc/login", get(oidc_flow::login))
        .route("/auth/oidc/callback", get(oidc_flow::callback));
    r
}

fn me_view(st: &AppState, id: &Identity) -> J {
    json!({
        "user": id.user,
        "display_name": id.display_name,
        "kind": id.kind(),
        "admin": id.admin(),
        "groups": id.principal.groups,
        "csrf": id.csrf(),
        "auth_mode": st.auth.mode().as_str(),
    })
}

async fn info(
    State(st): State<Arc<AppState>>,
    id: Option<Extension<Identity>>,
) -> ApiResult<Response> {
    ok(json!({
        "mode": st.auth.mode().as_str(),
        "password_login": st.auth.mode() == AuthMode::Local,
        "oidc_login": st.auth.mode() == AuthMode::Oidc,
        "oidc_display_name": (st.auth.mode() == AuthMode::Oidc).then(|| st.auth.cfg.oidc.display_name.clone()),
        "user": id.map(|Extension(id)| me_view(&st, &id)),
    }))
}

async fn me(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    ok(me_view(&st, &id))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginReq {
    username: String,
    password: String,
}

async fn login(State(st): State<Arc<AppState>>, req: Request) -> ApiResult<Response> {
    if st.auth.mode() != AuthMode::Local {
        return Err(ApiError::from(problem(
            StatusCode::NOT_FOUND,
            "Not found",
            "password login is only available with auth.mode = \"local\"",
        )));
    }
    let ip = auth::peer_ip(&req).map(|i| i.to_string());
    let ua = req
        .headers()
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let body = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| {
            ApiError::from(problem(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Too large",
                "body too large",
            ))
        })?;
    let r: LoginReq = parse_body(&body)?;
    let now = cue_core::now_ms();
    if st.auth.locked_out(&r.username, now) {
        return Err(ApiError::from(problem(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many attempts",
            "too many failed logins; try again in 15 minutes",
        )));
    }
    let user = st.store.user_by_name(&r.username).map_err(internal)?;
    let password = r.password.clone();
    let candidate = user.clone();
    // argon2 is deliberately slow: keep it off the async workers.
    let valid = tokio::task::spawn_blocking(move || {
        match candidate.as_ref().and_then(|u| u.password_hash.as_deref()) {
            Some(h) => secret::verify_password(&password, h),
            None => {
                secret::dummy_verify(&password);
                false
            }
        }
    })
    .await
    .map_err(internal)?;
    let user = match user {
        Some(u) if valid && !u.disabled => u,
        _ => {
            st.auth.record_failure(&r.username, now);
            let _ = st
                .store
                .audit(now, &r.username, "login.failed", None, json!({"ip": ip}));
            return Err(ApiError::from(problem(
                StatusCode::UNAUTHORIZED,
                "Unauthorized",
                "wrong username or password",
            )));
        }
    };
    st.auth.clear_failures(&r.username);
    st.store
        .record_login(user.id, &user.groups, now)
        .map_err(internal)?;
    let (cookie_secret, session) =
        auth::new_session(&st, user.id, ip.clone(), ua, None).map_err(internal)?;
    let id = Identity {
        principal: st.auth.access().principal(&user.username, &user.groups),
        user: user.username.clone(),
        user_id: Some(user.id),
        display_name: user.display_name.clone(),
        via: Via::Session {
            id_hash: session.id_hash,
            csrf: session.csrf,
        },
    };
    audit(&st, &id, "login", None, json!({"ip": ip}));
    Ok((
        [(header::SET_COOKIE, st.auth.session_cookie(&cookie_secret))],
        json_resp(StatusCode::OK, me_view(&st, &id)),
    )
        .into_response())
}

async fn logout(
    State(st): State<Arc<AppState>>,
    id: Option<Extension<Identity>>,
) -> ApiResult<Response> {
    #[allow(unused_mut)]
    let mut idp_logout: Option<String> = None;
    if let Some(Extension(id)) = id
        && let Via::Session { id_hash, .. } = &id.via
    {
        let _id_token = st
            .store
            .session(id_hash)
            .map_err(internal)?
            .and_then(|s| s.id_token);
        st.store.delete_session(id_hash).map_err(internal)?;
        audit(&st, &id, "logout", None, json!({}));
        // Also end the IdP session, or "Log in" would sign straight back in.
        #[cfg(feature = "oidc")]
        if let (Some(o), Some(t)) = (&st.oidc, _id_token.as_deref()) {
            idp_logout = o.logout_url(t).await;
        }
    }
    let cookie = [(header::SET_COOKIE, st.auth.clear_cookie())];
    Ok(match idp_logout {
        Some(url) => (
            cookie,
            json_resp(StatusCode::OK, json!({ "logout_url": url })),
        )
            .into_response(),
        None => (StatusCode::NO_CONTENT, cookie).into_response(),
    })
}

/// Tokens belong to people who logged in interactively: not to anonymous
/// users, and tokens can't mint more tokens.
fn token_owner(id: &Identity) -> ApiResult<i64> {
    match (&id.via, id.user_id) {
        (Via::Session { .. } | Via::Proxy, Some(uid)) => Ok(uid),
        (Via::Token { .. }, _) => Err(forbidden("API tokens can't manage tokens; log in instead")),
        _ => Err(forbidden(
            "tokens need a user account (auth.mode is \"none\")",
        )),
    }
}

async fn my_tokens(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    let uid = token_owner(&id)?;
    ok(json!({ "items": st.store.tokens(Some(uid)).map_err(internal)? }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateToken {
    name: String,
    expires_days: Option<u32>,
}

async fn create_token(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    body: axum::body::Bytes,
) -> ApiResult<Response> {
    let uid = token_owner(&id)?;
    let r: CreateToken = parse_body(&body)?;
    let invalid = |d: &str| {
        ApiError::from(problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid token request",
            d,
        ))
    };
    let name = r.name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(invalid("name must be 1-100 characters"));
    }
    let cfg = &st.auth.cfg;
    let days = r.expires_days.unwrap_or(cfg.token_default_days);
    if days == 0 || days > cfg.token_max_days {
        return Err(invalid(&format!(
            "expires_days must be between 1 and {}",
            cfg.token_max_days
        )));
    }
    let now = cue_core::now_ms();
    let t = secret::new_api_token();
    let row = TokenRow {
        id: t.id,
        kind: TokenKind::Personal,
        owner_id: Some(uid),
        owner: Some(id.user.clone()),
        name: name.to_string(),
        hash: t.hash,
        scope: None,
        created_at: now,
        expires_at: Some(now + i64::from(days) * 86_400_000),
        last_used_at: None,
        revoked_at: None,
    };
    st.store.create_token(&row).map_err(internal)?;
    audit(
        &st,
        &id,
        "token.create",
        Some(&row.id),
        json!({"name": row.name}),
    );
    let mut v = serde_json::to_value(&row).map_err(internal)?;
    v["token"] = json!(t.token);
    Ok(json_resp(StatusCode::CREATED, v))
}

async fn revoke_my_token(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Path(token_id): Path<String>,
) -> ApiResult<Response> {
    let uid = token_owner(&id)?;
    if !st
        .store
        .revoke_token(&token_id, Some(uid), cue_core::now_ms())
        .map_err(internal)?
    {
        return Err(not_found("token"));
    }
    audit(&st, &id, "token.revoke", Some(&token_id), json!({}));
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn my_sessions(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    let Some(uid) = id.user_id else {
        return ok(json!({ "items": [] }));
    };
    let current = match &id.via {
        Via::Session { id_hash, .. } => Some(id_hash.clone()),
        _ => None,
    };
    let items: Vec<J> = st
        .store
        .sessions_for(uid)
        .map_err(internal)?
        .into_iter()
        .map(|s| {
            let mut v = serde_json::to_value(&s).unwrap_or_default();
            v["current"] = json!(current.as_deref() == Some(s.id_hash.as_str()));
            v
        })
        .collect();
    ok(json!({ "items": items }))
}

async fn revoke_my_session(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Path(public_id): Path<String>,
) -> ApiResult<Response> {
    let uid = id.user_id.ok_or_else(|| not_found("session"))?;
    if !st
        .store
        .delete_session_public(uid, &public_id)
        .map_err(internal)?
    {
        return Err(not_found("session"));
    }
    audit(&st, &id, "session.revoke", Some(&public_id), json!({}));
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn admin_users(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    require_admin(&id)?;
    ok(json!({ "items": st.store.list_users().map_err(internal)? }))
}

async fn admin_tokens(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    require_admin(&id)?;
    ok(json!({ "items": st.store.tokens(None).map_err(internal)? }))
}

async fn admin_revoke_token(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Path(token_id): Path<String>,
) -> ApiResult<Response> {
    require_admin(&id)?;
    if !st
        .store
        .revoke_token(&token_id, None, cue_core::now_ms())
        .map_err(internal)?
    {
        return Err(not_found("token"));
    }
    audit(
        &st,
        &id,
        "token.revoke",
        Some(&token_id),
        json!({"admin": true}),
    );
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize, Default)]
struct AuditQuery {
    cursor: Option<String>,
    limit: Option<usize>,
}

async fn admin_audit(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Response> {
    require_admin(&id)?;
    let page = st
        .store
        .list_audit(q.limit.unwrap_or(100), q.cursor.as_deref())
        .map_err(internal)?;
    ok(serde_json::to_value(page).map_err(internal)?)
}

/// The browser side of OIDC login: redirect to the IdP, handle the callback.
#[cfg(feature = "oidc")]
mod oidc_flow {
    use super::*;
    use crate::oidc::{self, STATE_COOKIE};
    use crate::store::UserKind;
    use axum::http::HeaderMap;

    fn state_cookie(st: &AppState, value: &str, max_age: u32) -> String {
        format!(
            "{STATE_COOKIE}={value}; Path=/api/v1/auth/oidc; HttpOnly; SameSite=Lax; Max-Age={max_age}{}",
            if st.auth.secure_cookies {
                "; Secure"
            } else {
                ""
            }
        )
    }

    fn redirect(location: &str, cookies: &[String]) -> Response {
        let mut h = HeaderMap::new();
        if let Ok(v) = location.parse() {
            h.insert(header::LOCATION, v);
        }
        for c in cookies {
            if let Ok(v) = c.parse() {
                h.append(header::SET_COOKIE, v);
            }
        }
        h.insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
        (StatusCode::FOUND, h).into_response()
    }

    /// Back to the login page with a message (and the state cookie cleared).
    fn fail(st: &AppState, msg: &str) -> Response {
        let msg: String = msg.chars().take(200).collect();
        redirect(
            &format!("/login?error={}", oidc::form_encode(&msg)),
            &[state_cookie(st, "", 0)],
        )
    }

    pub async fn login(State(st): State<Arc<AppState>>, req: Request) -> Response {
        let Some(o) = &st.oidc else {
            return problem(
                StatusCode::NOT_FOUND,
                "Not found",
                "OIDC login is not enabled",
            );
        };
        let q = req.uri().query().unwrap_or("");
        let next = oidc::safe_next(oidc::query_param(q, "next").as_deref());
        match o.begin(next).await {
            Ok((state, url)) => redirect(&url, &[state_cookie(&st, &state, 600)]),
            Err(e) => {
                crate::warn!("oidc: cannot start login: {e}");
                fail(
                    &st,
                    "The identity provider is unavailable. Try again later.",
                )
            }
        }
    }

    pub async fn callback(State(st): State<Arc<AppState>>, req: Request) -> Response {
        let Some(o) = &st.oidc else {
            return problem(
                StatusCode::NOT_FOUND,
                "Not found",
                "OIDC login is not enabled",
            );
        };
        let q = req.uri().query().unwrap_or("").to_string();
        let qp = |k: &str| oidc::query_param(&q, k);
        let ip = auth::peer_ip(&req).map(|i| i.to_string());
        let ua = req
            .headers()
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let now = cue_core::now_ms();
        let failed = |reason: &str| {
            let _ = st.store.audit(
                now,
                "-",
                "login.failed",
                None,
                json!({"via": "oidc", "reason": reason, "ip": ip}),
            );
        };

        if let Some(err) = qp("error") {
            let msg = qp("error_description").unwrap_or(err);
            failed(&msg);
            return fail(&st, &format!("The identity provider said: {msg}"));
        }
        let state = qp("state").unwrap_or_default();
        // The state must belong to this browser (prevents login CSRF).
        let bound = auth::cookie_value(req.headers(), STATE_COOKIE)
            .is_some_and(|c| !state.is_empty() && secret::ct_eq(c, &state));
        if !bound {
            failed("state mismatch");
            return fail(
                &st,
                "This login didn't start in this browser. Please try again.",
            );
        }
        let Some(code) = qp("code") else {
            failed("no code");
            return fail(&st, "The identity provider sent no authorization code.");
        };
        let (who, next, id_token) = match o.finish(&state, &code).await {
            Ok(v) => v,
            Err(e) => {
                crate::warn!("oidc: login failed: {e}");
                failed(&e);
                return fail(&st, &format!("Login failed: {e}"));
            }
        };
        let user =
            match st
                .store
                .upsert_external_user(&who.username, UserKind::Oidc, &who.groups, now)
            {
                Ok(u) => u,
                Err(e) => {
                    crate::warn!("oidc: storing user: {e}");
                    return fail(&st, "Login failed: internal error");
                }
            };
        if user.disabled {
            failed("user disabled");
            return fail(&st, "Your Cue account is disabled.");
        }
        if who.display_name.is_some() && who.display_name != user.display_name {
            let _ = st
                .store
                .set_display_name(user.id, who.display_name.as_deref());
        }
        let (secret_value, session) =
            match auth::new_session(&st, user.id, ip.clone(), ua, Some(id_token)) {
                Ok(v) => v,
                Err(e) => {
                    crate::warn!("oidc: creating session: {e}");
                    return fail(&st, "Login failed: internal error");
                }
            };
        let id = Identity {
            principal: st.auth.access().principal(&user.username, &who.groups),
            user: user.username.clone(),
            user_id: Some(user.id),
            display_name: who.display_name.clone(),
            via: Via::Session {
                id_hash: session.id_hash,
                csrf: session.csrf,
            },
        };
        audit(&st, &id, "login", None, json!({"via": "oidc", "ip": ip}));
        redirect(
            &next,
            &[
                st.auth.session_cookie(&secret_value),
                state_cookie(&st, "", 0),
            ],
        )
    }
}

// ---------------------------------------------------------------------------
// Personal notification subscriptions (DESIGN §11.2)
// ---------------------------------------------------------------------------

fn subscriber(id: &Identity) -> ApiResult<i64> {
    id.user_id
        .ok_or_else(|| forbidden("subscriptions need a user account"))
}

async fn my_subscriptions(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    let uid = subscriber(&id)?;
    ok(json!({
        "items": st.store.subscriptions_for_user(uid).map_err(internal)?,
        "url_prefixes": st.subscriptions.url_prefixes,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewSubscription {
    script: String,
    events: Vec<String>,
    kind: String,
    url: String,
}

async fn create_subscription(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    body: axum::body::Bytes,
) -> ApiResult<Response> {
    use cue_core::access::Perm;
    let uid = subscriber(&id)?;
    let req: NewSubscription = parse_body(&body)?;
    let invalid = |d: &str| {
        ApiError::from(problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid subscription",
            d,
        ))
    };
    let loaded = st.loaded();
    let script = loaded
        .scripts
        .get(&req.script)
        .ok_or_else(|| not_found("script"))?;
    let perms = st.auth.perms(&id, script);
    if !perms.has(Perm::View) {
        return Err(not_found("script"));
    }
    if !perms.has(Perm::ViewRunsOwn) {
        return Err(forbidden("you can't see this script's runs"));
    }
    if req.events.is_empty() {
        return Err(invalid("pick at least one event"));
    }
    if let Some(bad) = req
        .events
        .iter()
        .find(|e| !cue_core::config::NOTIFY_EVENTS.contains(&e.as_str()))
    {
        return Err(invalid(&format!("unknown event {bad:?}")));
    }
    if req.kind != "ntfy" && req.kind != "webhook" {
        return Err(invalid("kind must be \"ntfy\" or \"webhook\""));
    }
    if !st.subscriptions.allows(&req.url) {
        return Err(invalid(&if st.subscriptions.url_prefixes.is_empty() {
            "personal subscriptions are disabled on this server".to_string()
        } else {
            format!(
                "the URL must start with one of the allowed prefixes: {}",
                st.subscriptions.url_prefixes.join(", ")
            )
        }));
    }
    let sid = st
        .store
        .create_subscription(uid, &req.script, &req.events, &req.kind, &req.url)
        .map_err(internal)?;
    audit(
        &st,
        &id,
        "subscription.create",
        Some(&sid.to_string()),
        json!({"script": req.script}),
    );
    let row = st
        .store
        .subscriptions_for_user(uid)
        .map_err(internal)?
        .into_iter()
        .find(|s| s.id == sid);
    Ok(json_resp(
        StatusCode::CREATED,
        serde_json::to_value(row).map_err(internal)?,
    ))
}

async fn delete_subscription(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Path(sid): Path<i64>,
) -> ApiResult<Response> {
    let uid = subscriber(&id)?;
    if !st.store.delete_subscription(sid, uid).map_err(internal)? {
        return Err(not_found("subscription"));
    }
    audit(
        &st,
        &id,
        "subscription.delete",
        Some(&sid.to_string()),
        json!({}),
    );
    Ok(StatusCode::NO_CONTENT.into_response())
}
