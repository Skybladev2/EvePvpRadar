use crate::auth;
use crate::models::SystemInRange;

use crate::proximity::{get_proximity_routes_batch, MAX_RANGE_JUMPS};
use crate::render::{render_html_table_with_names, render_index_template, RenderCtx};
use crate::state::AppState;
use crate::util::{html_escape, http_date, now_unix, parse_kill_time};
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use base64::Engine;
use serde::Deserialize;
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

pub fn build_router(state: Arc<AppState>) -> Router {
    let metrics_state = state.clone();
    Router::new()
        .route("/readyz", get(readyz))
        .route("/api/config", get(auth::api_config))
        .route("/api/auth/login", get(auth::login))
        .route("/api/auth/callback", get(auth::callback))
        .route("/api/auth/logout", get(auth::logout).post(auth::logout))
        .route("/api/auth/location", get(auth::location))
        .route("/api/auth/militia", get(auth::militia))
        .route("/api/auth/waypoint", axum::routing::post(auth::waypoint))
        .route("/api/systems/search", get(systems_search))
        .route("/api/systems.json", get(serve_systems_json))
        .route("/api/types.json", get(serve_types_json))
        .route("/api/qualified_trade_hubs.json", get(serve_trade_hubs_json))
        .route("/api/proximity.html", get(proximity_handler))
        .route("/api/near_trade_hubs.html", get(near_trade_hubs_handler))
        .route("/api/jump_clones.json", get(jump_clones_json))
        .route("/legal.html", get(legal_handler))
        .route("/robots.txt", get(robots_handler))
        .route("/favicon.svg", get(favicon_handler))
        .route("/icons/{*path}", get(icons_handler))
        .route("/", get(index_handler))
        .route("/index.html", get(index_handler))
        .route("/debug", get(not_found))
        .route("/debug/{*path}", get(not_found))
        .route("/metrics", get(not_found))
        .fallback(not_found)
        .layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| {
            let state = metrics_state.clone();
            async move {
                let source = if req.headers().contains_key("X-Forwarded-For") || req.headers().contains_key("X-Real-IP") {
                    "frontend"
                } else {
                    "backend"
                };
                let resp = next.run(req).await;
                state.metrics.record_request(source, resp.status().as_u16());
                resp
            }
        }))
        .with_state(state)
}

async fn not_found() -> Response {
    not_found_response()
}

fn not_found_response() -> Response {
    (StatusCode::NOT_FOUND, "404 page not found\n").into_response()
}

async fn readyz(State(state): State<Arc<AppState>>, method: Method) -> Response {
    if method != Method::GET {
        return (StatusCode::METHOD_NOT_ALLOWED, "method not allowed").into_response();
    }
    if !state.cache.warmup_complete() {
        return (StatusCode::SERVICE_UNAVAILABLE, "starting up").into_response();
    }
    let mut resp = (StatusCode::OK, "ok\n").into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    resp
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    term: String,
}

async fn systems_search(State(state): State<Arc<AppState>>, headers: HeaderMap, Query(q): Query<SearchQuery>) -> Response {
    let mut results = Vec::new();
    if !q.term.is_empty() {
        let needle = q.term.to_lowercase();
        for sys in &state.world.snapshot().systems {
            if sys.system_name.to_lowercase().contains(&needle) {
                results.push((**sys).clone());
            }
            if results.len() >= 20 {
                break;
            }
        }
        results.sort_by(|a, b| a.system_name.cmp(&b.system_name));
    }
    let body = serde_json::to_vec(&results).unwrap_or_else(|_| b"[]".to_vec());
    let mut resp = text_response(&headers, "application/json", body, now_unix());
    resp.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    resp
}

const COMPRESSION_MIN_BYTES: usize = 1024;

/// Parse a q-value for one coding from an Accept-Encoding header.
fn encoding_quality(headers: &HeaderMap, name: &str) -> f32 {
    let Some(value) = headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()) else {
        return 0.0;
    };
    for part in value.split(',') {
        let mut pieces = part.trim().split(';');
        let token = pieces.next().unwrap_or("").trim();
        if !token.eq_ignore_ascii_case(name) {
            continue;
        }
        let mut quality = 1.0f32;
        for param in pieces {
            if let Some(q) = param.trim().strip_prefix("q=") {
                quality = q.parse().unwrap_or(0.0);
            }
        }
        return quality;
    }
    0.0
}

fn brotli_encode(body: &[u8]) -> Option<Vec<u8>> {
    // Quality 4 keeps compression fast enough for request-time rendering while
    // still beating gzip substantially on this HTML/table workload. All served
    // bodies are already buffered, so this does not change streaming behaviour.
    let mut reader = brotli::CompressorReader::new(body, 4096, 4, 22);
    let mut out = Vec::with_capacity(body.len() / 3);
    reader.read_to_end(&mut out).ok().map(|_| out)
}

fn gzip_encode(body: &[u8]) -> Option<Vec<u8>> {
    use flate2::write::GzEncoder;
    use flate2::Compression;
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(body).ok()?;
    enc.finish().ok()
}

fn encode_body(headers: &HeaderMap, body: Vec<u8>) -> (Vec<u8>, Option<&'static str>) {
    if body.len() < COMPRESSION_MIN_BYTES {
        return (body, None);
    }
    let br_q = encoding_quality(headers, "br");
    let gzip_q = encoding_quality(headers, "gzip");
    if br_q > 0.0 && br_q >= gzip_q {
        if let Some(encoded) = brotli_encode(&body) {
            return (encoded, Some("br"));
        }
    }
    if gzip_q > 0.0 {
        if let Some(encoded) = gzip_encode(&body) {
            return (encoded, Some("gzip"));
        }
    }
    (body, None)
}

fn weak_etag(body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(body);
    format!("W/\"{:x}\"", h.finalize())
}

fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    fn normalize(tag: &str) -> &str {
        tag.trim().strip_prefix("W/").unwrap_or(tag.trim())
    }
    let target = normalize(etag);
    if_none_match
        .split(',')
        .map(str::trim)
        .any(|candidate| candidate == "*" || normalize(candidate) == target)
}

fn not_modified(headers: &HeaderMap, etag: &str, last_modified: i64) -> bool {
    if let Some(imm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        return etag_matches(imm, etag);
    }
    if let Some(ims) = headers.get(header::IF_MODIFIED_SINCE).and_then(|v| v.to_str().ok()) {
        return parse_http_date(ims).map(|t| last_modified <= t).unwrap_or(false);
    }
    false
}

fn text_response(headers: &HeaderMap, content_type: &'static str, body: Vec<u8>, last_modified: i64) -> Response {
    let etag = weak_etag(&body);
    let etag_header = HeaderValue::from_str(&etag).unwrap();
    let lm_header = HeaderValue::from_str(&http_date(last_modified)).unwrap();
    if not_modified(headers, &etag, last_modified) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        resp.headers_mut().insert(header::ETAG, etag_header);
        resp.headers_mut().insert(header::LAST_MODIFIED, lm_header);
        resp.headers_mut().insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        return resp;
    }
    let compressible = content_type.starts_with("text/")
        || content_type.contains("json")
        || content_type.contains("javascript")
        || content_type.contains("svg")
        || content_type.contains("xml");
    let (encoded, encoding) = if compressible { encode_body(headers, body) } else { (body, None) };
    let mut resp = Response::new(Body::from(encoded));
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp.headers_mut().insert(header::ETAG, etag_header);
    resp.headers_mut().insert(header::LAST_MODIFIED, lm_header);
    resp.headers_mut().insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if let Some(encoding) = encoding {
        resp.headers_mut().insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }
    resp
}

fn file_last_modified(path: &std::path::Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or_else(now_unix)
}

fn serve_file(headers: &HeaderMap, path: std::path::PathBuf, content_type: &'static str) -> Response {
    match std::fs::read(&path) {
        Ok(data) => {
            let last_modified = file_last_modified(&path);
            let mut resp = text_response(headers, content_type, data, last_modified);
            resp.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
            resp
        }
        Err(_) => not_found_response(),
    }
}

async fn serve_systems_json(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve_file(&headers, state.cfg.generated_dir.join("systems.json"), "application/json")
}
async fn serve_types_json(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve_file(&headers, state.cfg.generated_dir.join("types.json"), "application/json")
}
async fn serve_trade_hubs_json(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve_file(&headers, state.cfg.data_dir.join("qualified_trade_hubs.json"), "application/json")
}

async fn jump_clones_json(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let rows = state.hubs_rows();
    let out: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|r| {
            serde_json::json!({
                "hub_name": r.hub_name,
                "hub_system_id": r.hub_system_id,
                "closest_station": {
                    "name": r.closest_station.0,
                    "system_name": r.closest_station.1,
                    "system_id": r.closest_station.2,
                    "station_id": r.closest_station.3,
                }
            })
        })
        .collect();
    let body = serde_json::to_vec(&out).unwrap_or_else(|_| b"[]".to_vec());
    text_response(&headers, "application/json", body, now_unix())
}

async fn proximity_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(session) = auth::get_session(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "Not authenticated\n").into_response();
    };
    let (system_id, system_name) = match auth::esi_location(&state, &session) {
        Ok(v) => v,
        Err(code) => return (code, "Failed to fetch location from ESI").into_response(),
    };
    let Some(start) = state.world.get_system(system_id) else {
        return (StatusCode::NOT_FOUND, "Unknown system").into_response();
    };
    let systems_with_kills = state.precalc.get_systems_with_precalculated_kills(&state.world);
    let targets: Vec<i32> = systems_with_kills.keys().copied().collect();
    let routes = get_proximity_routes_batch(
        &state.world,
        &state.route,
        &state.proximity,
        system_id,
        &targets,
        MAX_RANGE_JUMPS,
    );
    let now = now_unix();
    let mut result: Vec<SystemInRange> = Vec::new();
    for (target_id, kills) in &systems_with_kills {
        let Some(system) = state.world.get_system(*target_id) else { continue };
        let route_result = routes.get(target_id).cloned().unwrap_or_default();
        if route_result.dist < 0 {
            continue;
        }
        let mut regular = Vec::new();
        let mut highsec = Vec::new();
        for kill in kills {
            if kill.highsec_visible_for.is_empty() {
                regular.push(kill.clone());
            } else {
                highsec.push(kill.clone());
            }
        }
        let mut entry = SystemInRange {
            system_id: *target_id,
            name: system.system_name.clone(),
            dist: route_result.dist,
            security: system.security,
            recent_kills: regular,
            highsec_kills: highsec,
            route: route_result.route.clone(),
            ..Default::default()
        };
        if route_result.via_thera {
            entry.via_thera = true;
            entry.thera_dist = route_result.dist;
            entry.thera_info = format!("Route via {} ({} jumps)", route_result.thera_info, route_result.dist);
            entry.thera_inbound_signature = route_result.thera_inbound_sig.clone();
            entry.thera_outbound_signature = route_result.thera_outbound_sig.clone();
            entry.max_ship_size = route_result.max_ship_size.clone();
        }
        let mut weight = entry.dist as f64;
        if let Some(latest) = entry
            .recent_kills
            .iter()
            .filter_map(|k| parse_kill_time(&k.killmail_time))
            .max()
        {
            weight += ((now - latest) as f64) / 60.0;
        }
        entry.weight = weight;
        if entry.dist > MAX_RANGE_JUMPS {
            continue;
        }
        result.push(entry);
    }
    result.sort_by(|a, b| a.weight.partial_cmp(&b.weight).unwrap_or(std::cmp::Ordering::Equal));
    let mut ids = Vec::new();
    for s in &result {
        for kill in s.recent_kills.iter().take(3) {
            for a in &kill.attackers {
                if a.character_id != 0 {
                    ids.push(a.character_id);
                }
            }
        }
    }
    let (names, errors) = state.world.resolve_character_names(&ids);
    let ctx = RenderCtx {
        world: &state.world,
        cfg: &state.cfg,
        character_names: names,
        character_errors: errors,
    };
    let table = render_html_table_with_names(&result, "proximity", &ctx, &session.militia_short_name, &systems_with_kills);
    let meta = format!(
        "<div id=\"proximity-meta\" data-system-id=\"{system_id}\" data-system-name=\"{}\" style=\"display:none\"></div>",
        html_escape(&system_name)
    );
    let _ = start;
    text_response(&headers, "text/html; charset=utf-8", format!("{meta}{table}").into_bytes(), now)
}

async fn near_trade_hubs_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let faction = auth::get_session(&state, &headers)
        .map(|s| s.militia_short_name)
        .unwrap_or_default();
    let near = state.near_html_for(&faction);
    let body = if near.is_empty() { "<div>Loading…</div>".to_string() } else { near };
    let last_modified = {
        let t = *state.ready.last_rebuild.lock().unwrap();
        if t > 0 { t } else { now_unix() }
    };
    let mut resp = text_response(&headers, "text/html", body.into_bytes(), last_modified);
    resp.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    resp
}

async fn legal_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Ok(data) = std::fs::read(state.cfg.static_dir.join("legal.html")) else {
        return not_found().await;
    };
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(&data);
    let etag = format!("W/\"{:x}\"", h.finalize());
    let last_modified = state.start_time;
    if let Some(imm) = headers.get("If-None-Match").and_then(|v| v.to_str().ok()) {
        if imm == etag {
            let mut resp = StatusCode::NOT_MODIFIED.into_response();
            resp.headers_mut().insert(header::ETAG, HeaderValue::from_str(&etag).unwrap());
            resp.headers_mut().insert(header::LAST_MODIFIED, HeaderValue::from_str(&http_date(last_modified)).unwrap());
            return resp;
        }
    }
    if let Some(ims) = headers.get("If-Modified-Since").and_then(|v| v.to_str().ok()) {
        if parse_http_date(ims).map(|t| last_modified <= t).unwrap_or(false) {
            let mut resp = StatusCode::NOT_MODIFIED.into_response();
            resp.headers_mut().insert(header::ETAG, HeaderValue::from_str(&etag).unwrap());
            resp.headers_mut().insert(header::LAST_MODIFIED, HeaderValue::from_str(&http_date(last_modified)).unwrap());
            return resp;
        }
    }
    let mut resp = Response::new(Body::from(data));
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    resp.headers_mut().insert(header::ETAG, HeaderValue::from_str(&etag).unwrap());
    resp.headers_mut().insert(header::LAST_MODIFIED, HeaderValue::from_str(&http_date(last_modified)).unwrap());
    resp
}

fn parse_http_date(s: &str) -> Option<i64> {
    // Accept the RFC1123 form emitted by http_date; parsing the date substring is enough
    // for conditional GET comparisons at one-second resolution.
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let parts: Vec<&str> = s.split_whitespace().collect();
    if parts.len() < 6 {
        return None;
    }
    let day: i64 = parts[1].parse().ok()?;
    let mon = months.iter().position(|m| *m == parts[2])? as i64 + 1;
    let year: i64 = parts[3].parse().ok()?;
    let time: Vec<i64> = parts[4].split(':').filter_map(|x| x.parse().ok()).collect();
    if time.len() != 3 {
        return None;
    }
    let days = crate::util::parse_kill_time(&format!("{year:04}-{mon:02}-{day:02}T00:00:00Z"))? / 86400;
    Some(days * 86400 + time[0] * 3600 + time[1] * 60 + time[2])
}

async fn robots_handler(State(state): State<Arc<AppState>>, method: Method) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, "method not allowed").into_response();
    }
    let Ok(data) = std::fs::read(state.cfg.static_dir.join("robots.txt")) else {
        return not_found().await;
    };
    let mut resp = Response::new(Body::from(if method == Method::HEAD { Vec::new() } else { data }));
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    resp
}

async fn favicon_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve_file(&headers, state.cfg.static_dir.join("images/favicon.svg"), "image/svg+xml")
}

async fn icons_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Path(path): Path<String>) -> Response {
    if path.contains("..") || path.contains('/') || path.contains('\\') {
        return not_found().await;
    }
    let p = state.cfg.static_dir.join("icons").join(path);
    const TYPES: [(&str, &str); 4] = [
        ("png", "image/png"),
        ("svg", "image/svg+xml"),
        ("css", "text/css"),
        ("md", "text/markdown"),
    ];
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
    let ct = TYPES.iter().find(|(e, _)| *e == ext).map(|(_, c)| *c).unwrap_or("application/octet-stream");
    serve_file(&headers, p, ct)
}

async fn index_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    // record unique visitor using the same key inputs as the Go service
    let ip = headers
        .get("X-Forwarded-For")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(|v| v.trim().to_string())
        .or_else(|| headers.get("X-Real-IP").and_then(|v| v.to_str().ok()).map(|v| v.trim().to_string()))
        .unwrap_or_default();
    let ua = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("");
    state.metrics.record_site_root_visitor(&ip, ua);

    let session = auth::get_session(&state, &headers);
    if let Some(session) = session {
        let (jump, initial) = state.initial_index_parts(&session.militia_short_name);
        let auth_json = serde_json::json!({
            "authenticated": true,
            "characterID": session.character_id,
            "characterName": session.character_name,
            "militiaFactionID": session.militia_faction_id,
            "militiaShortName": session.militia_short_name,
        });
        return render_index_response(&state, &headers, &jump, &initial, &auth_json);
    }

    if let Some(cached) = state.ready.index_cache.read().unwrap().as_ref().map(|c| (c.html.clone(), c.last_modified)) {
        let (html, lm) = cached;
        return text_response(&headers, "text/html; charset=utf-8", html, lm);
    }

    let (jump, initial) = state.initial_index_parts("");
    let auth_json = serde_json::json!({ "authenticated": false });
    let resp = render_index_response(&state, &headers, &jump, &initial, &auth_json);
    // Cache the unauthenticated rendering.
    if resp.status() == StatusCode::OK {
        // The response body is not easily recoverable; re-render for the cache.
        if let Some(body) = render_index_body(&state, &jump, &initial, &auth_json) {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(&body);
            let etag = format!("W/\"{:x}\"", h.finalize());
            *state.ready.index_cache.write().unwrap() = Some(crate::state::CachedIndex {
                html: body.into_bytes(),
                etag,
                last_modified: now_unix(),
            });
        }
    }
    resp
}

fn render_index_body(
    state: &Arc<AppState>,
    jump: &str,
    initial: &str,
    auth_json: &serde_json::Value,
) -> Option<String> {
    let b64 = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(auth_json).ok()?);
    let (nullsec, lowsec) = crate::precalc::security_filter_labels(initial);
    let container_tag = std::env::var("IMAGE_TAG").unwrap_or_default();
    render_index_template(
        &state.assets,
        jump,
        initial,
        &nullsec,
        &lowsec,
        &state.cfg.donate_url,
        &state.cfg.donate_text,
        &container_tag,
        &b64,
        &state.trade_hub_filter_css(),
    )
}

fn render_index_response(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    jump: &str,
    initial: &str,
    auth_json: &serde_json::Value,
) -> Response {
    let Some(body) = render_index_body(state, jump, initial, auth_json) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response();
    };
    let last_modified = {
        let t = *state.ready.last_rebuild.lock().unwrap();
        if t > 0 { t } else { now_unix() }
    };
    text_response(headers, "text/html; charset=utf-8", body.into_bytes(), last_modified)
}


#[cfg(test)]
mod encoding_tests {
    use super::*;

    fn repetitive_body() -> Vec<u8> {
        "<tr><td>Jita</td><td>1.0</td></tr>".repeat(40_000).into_bytes()
    }

    #[test]
    fn brotli_is_preferred_and_roundtrips() {
        let body = repetitive_body();
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip, br"));
        let (encoded, encoding) = encode_body(&headers, body.clone());
        assert_eq!(encoding, Some("br"));
        assert!(encoded.len() < body.len() / 10, "brotli should shrink repetitive HTML substantially");
        let mut decoder = brotli::Decompressor::new(&encoded[..], 4096);
        let mut decoded = Vec::new();
        decoder.read_to_end(&mut decoded).unwrap();
        assert_eq!(decoded, body);
    }

    #[test]
    fn gzip_is_used_when_brotli_is_not_accepted() {
        let body = repetitive_body();
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
        let (encoded, encoding) = encode_body(&headers, body);
        assert_eq!(encoding, Some("gzip"));
        assert!(!encoded.is_empty());
    }

    #[test]
    fn response_sets_brotli_and_validators() {
        let body = repetitive_body();
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip, br"));
        let resp = text_response(&headers, "text/html", body, 100);
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers().get(header::CONTENT_ENCODING).unwrap(), "br");
        assert!(resp.headers().get(header::ETAG).is_some());
        assert!(resp.headers().get(header::LAST_MODIFIED).is_some());
        assert_eq!(resp.headers().get(header::VARY).unwrap(), "Accept-Encoding");
    }

    #[test]
    fn conditional_request_returns_304() {
        let body = repetitive_body();
        let etag = weak_etag(&body);
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&etag).unwrap());
        let resp = text_response(&headers, "text/html", body, 100);
        assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(resp.headers().get(header::ETAG).unwrap(), &HeaderValue::from_str(&etag).unwrap());
    }

    #[test]
    fn weak_etag_matches_conditional_requests() {
        let etag = r#"W/"abc123""#;
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static(r#"W/"abc123""#));
        assert!(not_modified(&headers, etag, 100));
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static(r#""abc123""#));
        assert!(not_modified(&headers, etag, 100));
        headers.remove(header::IF_NONE_MATCH);
        headers.insert(header::IF_MODIFIED_SINCE, HeaderValue::from_str(&http_date(100)).unwrap());
        assert!(not_modified(&headers, etag, 100));
        assert!(!not_modified(&headers, etag, 101));
    }
}
