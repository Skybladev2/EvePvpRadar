use crate::state::AppState;
use crate::util::now_unix;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use base64::Engine;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

pub const SESSION_COOKIE: &str = "eve_sso_session";
const AUTH_URL: &str = "https://login.eveonline.com/v2/oauth/authorize";
const TOKEN_URL: &str = "https://login.eveonline.com/v2/oauth/token";
const STATE_TIMEOUT: i64 = 600;
pub const SESSION_TIMEOUT: i64 = 86400;

#[derive(Clone, Debug)]
pub struct SsoSession {
    pub character_id: i32,
    pub character_name: String,
    pub militia_faction_id: i32,
    pub militia_short_name: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    pub created_at: i64,
}

pub fn normalize_origin(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    let Ok(u) = reqwest::Url::parse(raw) else { return String::new() };
    if u.scheme().is_empty() || u.host_str().is_none() {
        return String::new();
    }
    format!("{}://{}", u.scheme().to_lowercase(), u.host_str().unwrap_or("").to_lowercase())
}

fn random_token() -> String {
    use rand::RngCore;
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    base64::engine::general_purpose::URL_SAFE.encode(b)
}

pub fn parse_cookies(headers: &HeaderMap) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    if let Some(v) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in v.split(';') {
            if let Some((k, val)) = part.trim().split_once('=') {
                out.insert(k.trim().to_string(), val.trim().to_string());
            }
        }
    }
    out
}

fn session_id(headers: &HeaderMap) -> Option<String> {
    parse_cookies(headers).get(SESSION_COOKIE).cloned()
}

pub fn get_session(state: &AppState, headers: &HeaderMap) -> Option<SsoSession> {
    let sid = session_id(headers)?;
    let mut session = {
        let mut sessions = state.sessions.write().unwrap();
        let now = now_unix();
        if sessions.get(&sid).map(|s| s.created_at + SESSION_TIMEOUT <= now).unwrap_or(false) {
            sessions.remove(&sid);
            return None;
        }
        sessions.get(&sid)?.clone()
    };
    let now = now_unix();
    if session.expires_at <= now {
        if session.refresh_token.is_empty() {
            state.sessions.write().unwrap().remove(&sid);
            return None;
        }
        if refresh_token(state, &mut session).is_err() {
            state.sessions.write().unwrap().remove(&sid);
            return None;
        }
        if let Some(stored) = state.sessions.write().unwrap().get_mut(&sid) {
            *stored = session.clone();
        }
    } else if session.expires_at - now < 300 && !session.refresh_token.is_empty() {
        // Refresh outside the lock; keep the session if the refresh fails.
        if refresh_token(state, &mut session).is_ok() {
            if let Some(stored) = state.sessions.write().unwrap().get_mut(&sid) {
                *stored = session.clone();
            }
        }
    }
    Some(session)
}

fn refresh_token(state: &AppState, session: &mut SsoSession) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let auth = base64::engine::general_purpose::STANDARD
        .encode(format!("{}:{}", state.cfg.sso_client_id, state.cfg.sso_client_secret));
    let resp = client
        .post(TOKEN_URL)
        .header(header::AUTHORIZATION.as_str(), format!("Basic {auth}"))
        .header(header::CONTENT_TYPE.as_str(), "application/x-www-form-urlencoded")
        .header("User-Agent", &state.cfg.user_agent)
        .form(&[("grant_type", "refresh_token"), ("refresh_token", session.refresh_token.as_str())])
        .send()
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("token refresh failed: {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().map_err(|e| e.to_string())?;
    if let Some(at) = v.get("access_token").and_then(|x| x.as_str()) {
        session.access_token = at.to_string();
    }
    if let Some(rt) = v.get("refresh_token").and_then(|x| x.as_str()) {
        session.refresh_token = rt.to_string();
    }
    let expires = v.get("expires_in").and_then(|x| x.as_i64()).unwrap_or(1200);
    session.expires_at = now_unix() + expires;
    Ok(())
}

fn cookie_header(value: &str, secure: bool) -> String {
    let mut s = format!("{SESSION_COOKIE}={value}; Path=/; Max-Age={SESSION_TIMEOUT}; HttpOnly; SameSite=Lax");
    if secure {
        s.push_str("; Secure");
    }
    s
}

fn secure_cookie(state: &AppState, headers: &HeaderMap) -> bool {
    let env_secure = std::env::var("EVE_SSO_COOKIE_SECURE")
        .map(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    if env_secure {
        return true;
    }
    headers
        .get("X-Forwarded-Proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("https"))
        .unwrap_or(false)
        || state.cfg.sso_redirect_uri.starts_with("https://")
}

fn set_cors(state: &AppState, headers: &HeaderMap, resp: &mut Response) {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !origin.is_empty() {
        if state.cors_allowed.read().unwrap().iter().any(|o| o == origin) {
            if let Ok(v) = header::HeaderValue::from_str(origin) {
                resp.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
            }
            resp.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
                header::HeaderValue::from_static("true"),
            );
            resp.headers_mut().insert(header::VARY, header::HeaderValue::from_static("Origin"));
        }
    } else {
        resp.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            header::HeaderValue::from_static("*"),
        );
    }
    resp.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        header::HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    resp.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        header::HeaderValue::from_static("Content-Type, Authorization"),
    );
}

pub async fn api_config(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let level = if state.cfg.log_level_debug { "DEBUG" } else { "INFO" };
    let mut resp = Json(json!({ "logLevel": level })).into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, header::HeaderValue::from_static("application/json"));
    set_cors(&state, &headers, &mut resp);
    resp
}

pub async fn login(State(state): State<Arc<AppState>>) -> Response {
    if state.cfg.sso_client_id.is_empty() || state.cfg.sso_client_secret.is_empty() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "SSO not configured").into_response();
    }
    let st = random_token();
    {
        let mut states = state.states.write().unwrap();
        let now = now_unix();
        states.retain(|_, exp| *exp > now);
        if states.len() >= 10_000 {
            return (StatusCode::TOO_MANY_REQUESTS, "Too many pending logins").into_response();
        }
        states.insert(st.clone(), now + STATE_TIMEOUT);
    }
    let url = format!(
        "{AUTH_URL}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}",
        urlencode(&state.cfg.sso_client_id),
        urlencode(&state.cfg.sso_redirect_uri),
        urlencode("esi-location.read_location.v1 esi-location.read_online.v1 esi-ui.write_waypoint.v1 esi-characters.read_fw_stats.v1"),
        urlencode(&st)
    );
    Redirect::temporary(&url).into_response()
}

fn urlencode(s: &str) -> String {
    use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: String,
}

pub async fn callback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> Response {
    if !q.error.is_empty() {
        return (StatusCode::BAD_REQUEST, format!("SSO error: {}", q.error)).into_response();
    }
    if q.code.is_empty() || q.state.is_empty() {
        return (StatusCode::BAD_REQUEST, "Missing code or state").into_response();
    }
    let valid = {
        let mut states = state.states.write().unwrap();
        match states.remove(&q.state) {
            Some(exp) if exp > now_unix() => true,
            _ => false,
        }
    };
    if !valid {
        return (StatusCode::BAD_REQUEST, "Invalid or expired state").into_response();
    }
    let client = match reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to create token request").into_response(),
    };
    let auth = base64::engine::general_purpose::STANDARD
        .encode(format!("{}:{}", state.cfg.sso_client_id, state.cfg.sso_client_secret));
    let resp = match client
        .post(TOKEN_URL)
        .header(header::AUTHORIZATION.as_str(), format!("Basic {auth}"))
        .header(header::CONTENT_TYPE.as_str(), "application/x-www-form-urlencoded")
        .header("User-Agent", &state.cfg.user_agent)
        .form(&[("grant_type", "authorization_code"), ("code", q.code.as_str())])
        .send()
    {
        Ok(r) => r,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to exchange code for token").into_response(),
    };
    if !resp.status().is_success() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to exchange code for token").into_response();
    }
    let v: serde_json::Value = match resp.json() {
        Ok(v) => v,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to decode token response").into_response(),
    };
    let access_token = v.get("access_token").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let refresh_token = v.get("refresh_token").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let expires_in = v.get("expires_in").and_then(|x| x.as_i64()).unwrap_or(1200);
    let parts: Vec<&str> = access_token.split('.').collect();
    if parts.len() != 3 {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Invalid token format").into_response();
    }
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(parts[1])
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(parts[1]));
    let Ok(payload) = payload else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to decode token payload").into_response();
    };
    let claims: serde_json::Value = match serde_json::from_slice(&payload) {
        Ok(v) => v,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to parse token claims").into_response(),
    };
    let Some(sub) = claims.get("sub").and_then(|s| s.as_str()) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Invalid token: missing 'sub' claim").into_response();
    };
    let sub_parts: Vec<&str> = sub.split(':').collect();
    if sub_parts.len() != 3 {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Invalid token sub claim").into_response();
    }
    let Ok(character_id) = sub_parts[2].parse::<i32>() else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Invalid character ID in token").into_response();
    };
    let character_name = claims.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
    let sid = random_token();
    let mut session = SsoSession {
        character_id,
        character_name,
        militia_faction_id: 0,
        militia_short_name: String::new(),
        access_token,
        refresh_token,
        expires_at: now_unix() + expires_in,
        created_at: now_unix(),
    };
    if let Ok(fid) = fetch_character_militia(&state, &session.access_token, character_id) {
        session.militia_faction_id = fid;
        if let Some(f) = crate::world::faction_by_id(fid) {
            session.militia_short_name = f.short_name.to_string();
        }
    }
    state.sessions.write().unwrap().insert(sid.clone(), session);
    start_token_refresh_worker(state.clone(), sid.clone());
    let secure = secure_cookie(&state, &headers);
    let mut resp = Redirect::temporary(&format!("{}?auth=success", state.cfg.sso_frontend_url)).into_response();
    if let Ok(v) = header::HeaderValue::from_str(&cookie_header(&sid, secure)) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp
}

fn fetch_character_militia(state: &AppState, access_token: &str, character_id: i32) -> Result<i32, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let url = format!("https://esi.evetech.net/characters/{character_id}/fw/stats/?datasource=tranquility");
    let resp = client
        .get(&url)
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {access_token}"))
        .header("User-Agent", &state.cfg.user_agent)
        .send()
        .map_err(|e| e.to_string())?;
    if resp.status() == StatusCode::NOT_FOUND {
        return Ok(0);
    }
    if !resp.status().is_success() {
        return Err(format!("ESI returned status {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().map_err(|e| e.to_string())?;
    Ok(v.get("faction_id").and_then(|x| x.as_i64()).unwrap_or(0) as i32)
}

/// Refresh a session shortly before token expiry, rescheduling after each success.
fn start_token_refresh_worker(state: Arc<AppState>, session_id: String) {
    std::thread::spawn(move || loop {
        let (expires_at, lifetime, created_at) = {
            let sessions = state.sessions.read().unwrap();
            let Some(s) = sessions.get(&session_id) else { return };
            (s.expires_at, s.expires_at - now_unix(), s.created_at)
        };
        if created_at + SESSION_TIMEOUT <= now_unix() {
            state.sessions.write().unwrap().remove(&session_id);
            return;
        }
        if lifetime <= 0 {
            return;
        }
        // Refresh at 80% of the token lifetime, with a one-minute floor.
        let mut delay = lifetime * 80 / 100;
        if delay < 1 {
            delay = lifetime - 60;
        }
        if delay < 1 {
            delay = 60;
        }
        std::thread::sleep(std::time::Duration::from_secs(delay as u64));

        let mut session = {
            let sessions = state.sessions.read().unwrap();
            let Some(s) = sessions.get(&session_id) else { return };
            if s.expires_at - now_unix() > 300 {
                continue; // another request already refreshed it
            }
            s.clone()
        };
        if refresh_token(&state, &mut session).is_ok() {
            if let Some(stored) = state.sessions.write().unwrap().get_mut(&session_id) {
                stored.access_token = session.access_token;
                stored.refresh_token = session.refresh_token;
                stored.expires_at = session.expires_at;
            }
        } else {
            // Keep the session; get_session will retry/delete on next access.
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
        let _ = expires_at;
    });
}

pub async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(sid) = session_id(&headers) {
        state.sessions.write().unwrap().remove(&sid);
    }
    let secure = secure_cookie(&state, &headers);
    let mut resp = Redirect::temporary(&state.cfg.sso_frontend_url).into_response();
    if let Ok(v) = header::HeaderValue::from_str(&format!(
        "{SESSION_COOKIE}=; Path=/; Max-Age=-1; HttpOnly; SameSite=Lax{}",
        if secure { "; Secure" } else { "" }
    )) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp
}

pub async fn militia(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let session = get_session(&state, &headers);
    let mut short = String::new();
    if let Some(mut s) = session {
        if s.militia_faction_id == 0 {
            if let Ok(fid) = fetch_character_militia(&state, &s.access_token, s.character_id) {
                s.militia_faction_id = fid;
                if let Some(f) = crate::world::faction_by_id(fid) {
                    s.militia_short_name = f.short_name.to_string();
                }
                if let Some(sid) = session_id(&headers) {
                    if let Some(stored) = state.sessions.write().unwrap().get_mut(&sid) {
                        stored.militia_faction_id = s.militia_faction_id;
                        stored.militia_short_name = s.militia_short_name.clone();
                    }
                }
            }
        }
        short = s.militia_short_name;
    }
    Json(json!({ "militiaShortName": short })).into_response()
}

pub async fn location(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(session) = get_session(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "Not authenticated\n").into_response();
    };
    match esi_location(&state, &session) {
        Ok((sid, name)) => Json(json!({ "systemID": sid, "systemName": name })).into_response(),
        Err(code) => (code, "ESI request failed").into_response(),
    }
}

pub fn esi_location(state: &AppState, session: &SsoSession) -> Result<(i32, String), StatusCode> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let url = format!("https://esi.evetech.net/characters/{}/location/?datasource=tranquility", session.character_id);
    let resp = client
        .get(&url)
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {}", session.access_token))
        .header("User-Agent", &state.cfg.user_agent)
        .send()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if resp.status() == StatusCode::UNAUTHORIZED {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if !resp.status().is_success() {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let v: serde_json::Value = resp.json().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let sid = v.get("solar_system_id").and_then(|x| x.as_i64()).unwrap_or(0) as i32;
    Ok((sid, state.world.system_name(sid)))
}

#[derive(Deserialize)]
pub struct WaypointBody {
    #[serde(default)]
    system_id: i32,
    #[serde(default)]
    station_id: i32,
    #[serde(default)]
    is_first: Option<bool>,
}

pub async fn waypoint(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let Some(session) = get_session(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "Not authenticated\n").into_response();
    };
    let Ok(req): Result<WaypointBody, _> = serde_json::from_str(&body) else {
        return (StatusCode::BAD_REQUEST, "Invalid request body").into_response();
    };
    if req.system_id == 0 {
        return (StatusCode::BAD_REQUEST, "system_id is required").into_response();
    }
    // Online check
    let client = match reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to verify character online status").into_response(),
    };
    let online_url = format!("https://esi.evetech.net/characters/{}/online/?datasource=tranquility", session.character_id);
    let online_resp = client
        .get(&online_url)
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {}", session.access_token))
        .header("User-Agent", &state.cfg.user_agent)
        .send();
    match online_resp {
        Ok(r) if r.status() == StatusCode::UNAUTHORIZED => {
            return (StatusCode::UNAUTHORIZED, "Invalid or expired token").into_response();
        }
        Ok(r) if r.status().is_success() => {
            if let Ok(v) = r.json::<serde_json::Value>() {
                if !v.get("online").and_then(|x| x.as_bool()).unwrap_or(false) {
                    return (StatusCode::CONFLICT, "Character is offline. Log into EVE Online and try again.").into_response();
                }
            }
        }
        _ => return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to verify character online status").into_response(),
    }
    let system_name = {
        let n = state.world.system_name(req.system_id);
        if n.is_empty() { format!("System {}", req.system_id) } else { n }
    };
    let mut destination = req.system_id;
    if req.station_id > 0 {
        if let Some(st) = state.world.verify_station_id(req.station_id) {
            if st.system_id == req.system_id {
                destination = req.station_id;
            }
        }
    }
    let clear = req.is_first.unwrap_or(true);
    let url = format!(
        "https://esi.evetech.net/ui/autopilot/waypoint/?destination_id={destination}&add_to_beginning=false&clear_other_waypoints={clear}&datasource=tranquility"
    );
    let resp = client
        .post(&url)
        .header(header::AUTHORIZATION.as_str(), format!("Bearer {}", session.access_token))
        .header("User-Agent", &state.cfg.user_agent)
        .send();
    match resp {
        Ok(r) if r.status() == StatusCode::UNAUTHORIZED => {
            (StatusCode::UNAUTHORIZED, "Invalid or expired token").into_response()
        }
        Ok(r) if r.status().is_success() || r.status() == StatusCode::NO_CONTENT => {
            Json(json!({ "success": true, "systemID": req.system_id, "systemName": system_name })).into_response()
        }
        Ok(r) => (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to set waypoint: {}", r.status())).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "Failed to set waypoint via ESI").into_response(),
    }
}

pub fn cors_preflight(state: &AppState, headers: &HeaderMap) -> Response {
    let mut resp = StatusCode::OK.into_response();
    set_cors(state, headers, &mut resp);
    resp
}
