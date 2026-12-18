use crate::config::Config;
use crate::models::{CachedKillmail, SystemInRange};
use crate::precalc::{display_security_value, is_lawless_for_filter, security_filter_band};
use crate::route::{RouteFinder, THERA_SYSTEM_ID, ZARZAKH_SYSTEM_ID};
use crate::util::{display_security, html_escape, parse_kill_time, now_unix};
use crate::world::{faction_by_id, faction_by_short, World};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::sync::OnceLock;

static STANDING_ICON: OnceLock<String> = OnceLock::new();
static RUNNING_ICON: OnceLock<String> = OnceLock::new();
static FILTER_ICON: OnceLock<String> = OnceLock::new();

pub struct RenderAssets {
    pub static_dir: std::path::PathBuf,
    pub ship_icons_style: String,
    pub militia_icons_style: String,
    pub login_large: String,
    pub login_small: String,
    pub app_js: String,
    pub page_styles: String,
}

fn read_static(cfg: &Config, rel: &str) -> Option<String> {
    std::fs::read_to_string(cfg.static_dir.join(rel)).ok()
}

fn svg_with_class(svg: &str, class_attr: &str) -> String {
    let svg = svg.trim();
    svg.replacen("<svg ", &format!("<svg {class_attr} "), 1)
}

pub fn standing_icon(cfg: &Config) -> String {
    STANDING_ICON
        .get_or_init(|| {
            read_static(cfg, "images/standing-human.svg")
                .map(|s| svg_with_class(&s, "class='pilot-icon' width='0.38em' height='1em' aria-hidden='true' focusable='false' role='presentation'"))
                .unwrap_or_else(|| "<svg class='pilot-icon' viewBox='0 0 24 24' width='1em' height='1em' aria-hidden='true' focusable='false' role='presentation'><circle cx='12' cy='7' r='2.2' fill='#9a9a9a'/><rect x='10' y='9' width='4' height='8' rx='1' fill='#9a9a9a'/><rect x='9' y='17' width='2' height='5' fill='#9a9a9a'/><rect x='13' y='17' width='2' height='5' fill='#9a9a9a'/></svg>".to_string())
        })
        .clone()
}

pub fn running_icon(cfg: &Config) -> String {
    RUNNING_ICON
        .get_or_init(|| {
            read_static(cfg, "images/running-human.svg")
                .map(|s| svg_with_class(&s, "class='pilot-icon' width='1.07em' height='1em' aria-hidden='true' focusable='false' role='presentation'"))
                .unwrap_or_else(|| "<svg class='pilot-icon' viewBox='0 0 24 24' width='1em' height='1em' aria-hidden='true' focusable='false' role='presentation'><circle cx='12' cy='12' r='8.2' fill='none' stroke='#9a9a9a' stroke-width='2.2'/><circle cx='12' cy='12' r='5.6' fill='none' stroke='#9a9a9a' stroke-width='2.2'/><path d='M10 9.8l2 2.2-2 2.2h2.1l2-2.2-2-2.2H10z' fill='#9a9a9a'/></svg>".to_string())
        })
        .clone()
}

pub fn filter_icon(cfg: &Config) -> String {
    FILTER_ICON
        .get_or_init(|| {
            read_static(cfg, "images/filter.svg")
                .map(|s| svg_with_class(&s, "class='pilot-filter-icon' width='0.75em' height='0.75em' aria-hidden='true' focusable='false' role='presentation'"))
                .unwrap_or_else(|| "<svg width='1em' height='1em' viewBox='0 0 24 24' aria-hidden='true'><path d='M3 5h18l-7 8v6l-4-2v-4z' fill='currentColor'/></svg>".to_string())
        })
        .clone()
}

fn base64_encode(data: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub fn build_assets(cfg: &Config) -> RenderAssets {
    let mut icons: Vec<_> = std::fs::read_dir(cfg.static_dir.join("icons"))
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    icons.sort();
    let mut ship_icons_style = String::from("<style id=\"embedded-ship-icons\">\n");
    for p in icons {
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
        if !name.to_lowercase().ends_with(".png") {
            continue;
        }
        let base = name.trim_end_matches(".png");
        if !base.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        if let Ok(data) = std::fs::read(&p) {
            let b64 = base64_encode(&data);
            ship_icons_style.push_str(&format!(
                ".ship-type-icon.ship-type-icon--{base}{{background-image:url(data:image/png;base64,{b64})}}\n"
            ));
        }
    }
    ship_icons_style.push_str("</style>\n");

    let mut images: Vec<_> = std::fs::read_dir(cfg.static_dir.join("images"))
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    images.sort();
    let mut militia_icons_style = String::from("<style>");
    for p in images {
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
        if !name.to_lowercase().ends_with("_32.png") {
            continue;
        }
        let base = name.trim_end_matches("_32.png");
        if let Ok(data) = std::fs::read(&p) {
            let b64 = base64_encode(&data);
            militia_icons_style.push_str(&format!(
                ".militia-icon.militia-icon--{base}{{background-image:url(data:image/png;base64,{b64})}}\n"
            ));
        }
    }
    militia_icons_style.push_str("</style>\n");

    // PNGs are binary, so read the bytes directly. Go's embedLoginImages does
    // the same; reading them as UTF-8 silently produced empty data URIs.
    let login_large = std::fs::read(cfg.static_dir.join("images/eve-sso-login-black-large.png"))
        .map(|d| {
            // Go renders this value through html/template in a URL attribute, which
            // escapes '+' as &#43;. Match that so both backends emit identical bytes.
            format!("data:image/png;base64,{}", base64_encode(&d)).replace('+', "&#43;")
        })
        .unwrap_or_default();
    let login_small = std::fs::read(cfg.static_dir.join("images/eve-sso-login-black-small.png"))
        .map(|d| format!("data:image/png;base64,{}", base64_encode(&d)))
        .unwrap_or_default();
    let app_js = read_static(cfg, "app.js").unwrap_or_default();
    let page_styles = read_static(cfg, "styles.css")
        .map(|s| format!("<style>{s}</style>"))
        .unwrap_or_default();
    RenderAssets {
        static_dir: cfg.static_dir.clone(),
        ship_icons_style,
        militia_icons_style,
        login_large,
        login_small,
        app_js,
        page_styles,
    }
}

// --- UedamaScout live status (cached; false in mock mode) ---
static UEDAMA_LIVE: AtomicBool = AtomicBool::new(false);
static UEDAMA_CHECKED_AT: Mutex<i64> = Mutex::new(0);
static UEDAMA_PROBING: AtomicBool = AtomicBool::new(false);

pub fn is_uedama_scout_monitored(name: &str) -> bool {
    matches!(
        name.trim().to_lowercase().as_str(),
        "uedama" | "sivala" | "gheth" | "ohide" | "odin" | "ahbazon" | "tama" | "josekorn" | "sasoutikh" | "esescama"
    )
}

pub fn is_uedama_scout_live(world: &World) -> bool {
    if world.mock_data {
        return false;
    }
    let now = now_unix();
    {
        let checked = UEDAMA_CHECKED_AT.lock().unwrap();
        if now - *checked < 60 {
            return UEDAMA_LIVE.load(Ordering::Acquire);
        }
    }
    // Never block page rendering on Twitch. The first request after startup or
    // after the 60s TTL returns the last known value while a single background
    // probe refreshes it, matching the Go backend's non-blocking behavior.
    if !UEDAMA_PROBING.swap(true, Ordering::AcqRel) {
        std::thread::spawn(|| {
            let live = probe_uedama();
            UEDAMA_LIVE.store(live, Ordering::Release);
            *UEDAMA_CHECKED_AT.lock().unwrap() = now_unix();
            UEDAMA_PROBING.store(false, Ordering::Release);
        });
    }
    UEDAMA_LIVE.load(Ordering::Acquire)
}

fn probe_uedama() -> bool {
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    else {
        return false;
    };
    let Ok(resp) = client.get("https://www.twitch.tv/uedamascout").send() else { return false };
    let Ok(body) = resp.text() else { return false };
    let page = body.to_lowercase();
    page.contains("\"islivebroadcast\":true") || page.contains("\"is_live\":true") || page.contains("\"islive\":true")
}

// --- Security / hub helpers ---

pub fn security_color(security_value: f64) -> &'static str {
    let d = display_security(security_value);
    let key = (d * 10.0).round() as i32;
    match key {
        10 => "#2E74DF",
        9 => "#3B9CEC",
        8 => "#49D0F1",
        7 => "#5CDCA6",
        6 => "#72E352",
        5 => "#EEFF83",
        4 => "#E06A0B",
        3 => "#CE4610",
        2 => "#BC1211",
        1 => "#6C2222",
        _ => "#8D3263",
    }
}

pub fn is_primary_trade_hub(world: &World, system_id: i32) -> bool {
    world.trade_hubs.iter().any(|h| h.system_id == system_id && h.r#type == "primary")
}

pub fn trade_hub_system_id(world: &World, name: &str) -> i32 {
    world.trade_hubs.iter().find(|h| h.name == name).map(|h| h.system_id).unwrap_or(0)
}

#[derive(Clone, Debug, Default)]
pub struct HubClosestStationRow {
    pub hub_name: String,
    pub hub_system_id: i32,
    pub hub_station: Option<(String, String, i32)>,
    pub closest_station: (String, String, i32, i32),
}

pub fn get_hubs_closest_jump_clones_data(world: &World, route: &RouteFinder) -> Vec<HubClosestStationRow> {
    let mut result = Vec::with_capacity(world.trade_hubs.len());
    for hub in &world.trade_hubs {
        if hub.r#type != "primary" && hub.r#type != "special" {
            continue;
        }
        let Some(hub_system) = world.get_system(hub.system_id) else { continue };
        if hub.r#type == "special" {
            let mut hub_station_id = hub.station_id;
            if hub_station_id == 0 && !hub.station_name.is_empty() {
                hub_station_id = world.station_id_by_name(hub.system_id, &hub.station_name);
                if hub_station_id == 0 {
                    hub_station_id = world.station_id_for_system(hub.system_id);
                }
            }
            let mut row = HubClosestStationRow {
                hub_name: hub.name.clone(),
                hub_system_id: hub.system_id,
                ..Default::default()
            };
            if !hub.station_name.is_empty() {
                row.hub_station = Some((hub.station_name.clone(), hub_system.system_name.clone(), hub_station_id));
            }
            result.push(row);
            continue;
        }
        let mut best: Option<&crate::models::JumpCloneStation> = None;
        let mut best_jumps = -1;
        for jc in &world.jump_clone_stations {
            if jc.system_id == 0 {
                continue;
            }
            let Some(r) = route.find_shortest_route_with_thera(hub.system_id, jc.system_id, 0) else {
                continue;
            };
            if best_jumps < 0 || r.jumps < best_jumps {
                best_jumps = r.jumps;
                best = Some(jc);
            }
        }
        let Some(best) = best else { continue };
        let mut closest_station_id = best.station_id;
        if closest_station_id == 0 {
            closest_station_id = world.station_id_by_name(best.system_id, &best.name);
            if closest_station_id == 0 {
                closest_station_id = world.station_id_for_system(best.system_id);
            }
        }
        let mut row = HubClosestStationRow {
            hub_name: hub.name.clone(),
            hub_system_id: hub.system_id,
            closest_station: (best.name.clone(), best.system_name.clone(), best.system_id, closest_station_id),
            hub_station: None,
        };
        if !hub.station_name.is_empty() {
            let mut hid = world.station_id_by_name(hub.system_id, &hub.station_name);
            if hid == 0 {
                hid = world.station_id_for_system(hub.system_id);
            }
            row.hub_station = Some((hub.station_name.clone(), hub_system.system_name.clone(), hid));
        } else if best.system_id == hub.system_id {
            let mut hid = best.station_id;
            if hid == 0 {
                hid = world.station_id_by_name(best.system_id, &best.name);
                if hid == 0 {
                    hid = world.station_id_for_system(best.system_id);
                }
            }
            row.hub_station = Some((best.name.clone(), hub_system.system_name.clone(), hid));
        } else {
            row.hub_station = Some((String::new(), hub_system.system_name.clone(), world.station_id_for_system(hub.system_id)));
        }
        result.push(row);
    }
    result
}

pub fn render_trade_hub_filter_css(world: &World, route: &RouteFinder) -> String {
    let rows = get_hubs_closest_jump_clones_data(world, route);
    if rows.is_empty() {
        return String::new();
    }
    let mut b = String::from("<style>");
    for row in rows {
        let hub = html_escape(&row.hub_name.to_lowercase());
        if hub.is_empty() {
            continue;
        }
        b.push_str("body:has(.trade-hub-checkbox[data-trade-hub=\"");
        b.push_str(&hub);
        b.push_str("\"]:not(:checked)) tr[data-trade-hub-row=\"");
        b.push_str(&hub);
        b.push_str("\"]{display:none!important;}");
    }
    b.push_str("</style>");
    b
}

pub fn render_jump_clone_table_html(world: &World, route: &RouteFinder) -> String {
    let rows = get_hubs_closest_jump_clones_data(world, route);
    let mut b = String::new();
    for row in rows {
        let hub_text = match &row.hub_station {
            Some((name, _, _)) if !name.is_empty() => name.clone(),
            _ => row.hub_name.clone(),
        };
        let hub_system_name = row.hub_station.as_ref().map(|h| h.1.clone()).unwrap_or_else(|| row.hub_name.clone());
        let hub_station_id = row.hub_station.as_ref().map(|h| h.2).unwrap_or(0);
        b.push_str("<tr><td class='hub-checkbox'><input type='checkbox' class='trade-hub-checkbox' data-trade-hub='");
        b.push_str(&html_escape(&row.hub_name.to_lowercase()));
        b.push_str("' checked></td><td class='hub-name'><div class='station-with-btn'><span class='station-text'>");
        b.push_str(&html_escape(&hub_text));
        b.push_str("</span><button class='jump-clone-destination-btn' data-system-id='");
        b.push_str(&row.hub_system_id.to_string());
        b.push_str("' data-system-name='");
        b.push_str(&html_escape(&hub_system_name));
        if hub_station_id > 0 {
            b.push_str("' data-station-id='");
            b.push_str(&hub_station_id.to_string());
        }
        b.push_str("' style='display: none;'>Set destination</button></div></td>");
        let stations_match = row
            .hub_station
            .as_ref()
            .map(|h| !h.0.is_empty() && !row.closest_station.0.is_empty() && h.0 == row.closest_station.0)
            .unwrap_or(false);
        if stations_match {
            b.push_str("<td style='display: none;'></td>");
        } else if row.closest_station.0.is_empty() {
            b.push_str("<td></td>");
        } else {
            b.push_str("<td><div class='station-with-btn'><span class='station-text'>");
            b.push_str(&html_escape(&row.closest_station.0));
            b.push_str("</span><button class='jump-clone-destination-btn' data-system-id='");
            b.push_str(&row.closest_station.2.to_string());
            b.push_str("' data-system-name='");
            b.push_str(&html_escape(&row.closest_station.1));
            if row.closest_station.3 > 0 {
                b.push_str("' data-station-id='");
                b.push_str(&row.closest_station.3.to_string());
            }
            b.push_str("' style='display: none;'>Set destination</button></div></td>");
        }
        b.push_str("</tr>");
    }
    b
}

// --- Ship icons ---

pub fn ship_icon_filename_from_group(group_name: &str, is_npc: bool) -> String {
    let g = group_name.trim().to_lowercase();
    if g.is_empty() {
        return String::new();
    }
    let compact: String = g
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect();
    if compact.contains("citizenships") || compact.contains("citizenship") {
        return String::new();
    }
    let base = if compact.contains("blackops") {
        "battleship_16.png"
    } else if compact.contains("blockaderunner") {
        "industrial_16.png"
    } else if compact.contains("interceptor") {
        "frigate_16.png"
    } else if compact.contains("interdictor") {
        "destroyer_16.png"
    } else if compact.contains("covertops") {
        "frigate_16.png"
    } else if compact.contains("reconship") {
        "cruiser_16.png"
    } else if compact.contains("commandship") {
        "battleCruiser_16.png"
    } else if compact.contains("corvette") {
        "rookie_16.png"
    } else if compact.contains("deepspacetransport") {
        "industrial_16.png"
    } else if compact.contains("electronicattackship") {
        "frigate_16.png"
    } else if compact.contains("exhumer") {
        "miningBarge_16.png"
    } else if compact.contains("expeditioncommandship") {
        "battleCruiser_16.png"
    } else if compact.contains("hauler") {
        "industrial_16.png"
    } else if compact.contains("logistics") {
        "cruiser_16.png"
    } else if compact.contains("marauder") {
        "battleship_16.png"
    } else if compact.contains("prototypeexplorationship") {
        "frigate_16.png"
    } else if compact.contains("stealthbomber") {
        "frigate_16.png"
    } else if compact.contains("protectivesentry") {
        "protectiveSentry.png"
    } else if compact.contains("sentrygun") {
        "sentry.png"
    } else if compact.contains("sentry") {
        "sentry.png"
    } else if compact.contains("miningfrigate") {
        "miningFrigate_16.png"
    } else if compact.contains("miningbarge") {
        "miningBarge_16.png"
    } else if compact.contains("forceauxiliary") {
        "forceAuxiliary_16.png"
    } else if compact.contains("industrialcommand") {
        "industrialCommand_16.png"
    } else if compact.contains("battlecruis") {
        "battleCruiser_16.png"
    } else if compact.contains("battleship") {
        "battleship_16.png"
    } else if compact.contains("dreadnought") {
        "dreadnought_16.png"
    } else if compact.contains("supercarrier") {
        "supercarrier_16.png"
    } else if compact.contains("carrier") {
        "carrier_16.png"
    } else if compact.contains("titan") {
        "titan_16.png"
    } else if compact.contains("freighter") {
        "freighter_16.png"
    } else if compact.contains("destroyer") {
        "destroyer_16.png"
    } else if compact.contains("cruiser") && !compact.contains("battlecruis") {
        "cruiser_16.png"
    } else if compact.contains("frigate") {
        "frigate_16.png"
    } else if compact.contains("industrial") {
        "industrial_16.png"
    } else if compact.contains("capsule") {
        "capsule_16.png"
    } else if compact.contains("shuttle") {
        "shuttle_16.png"
    } else if compact.contains("rookie") {
        "rookie_16.png"
    } else {
        return String::new();
    };
    if is_npc {
        match base {
            "sentry.png" | "protectiveSentry.png" => base.to_string(),
            "supercarrier_16.png" => "npcsuperCarrier_16.png".to_string(),
            _ => format!("npc{base}"),
        }
    } else {
        base.to_string()
    }
}

pub fn ship_type_icon_html_from_group(group_name: &str, is_npc: bool) -> String {
    let filename = ship_icon_filename_from_group(group_name, is_npc);
    if filename.is_empty() {
        return String::new();
    }
    let base = filename.trim_end_matches(".png");
    if base.is_empty() || !base.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return String::new();
    }
    let tooltip = if group_name.trim().is_empty() { "Ship" } else { group_name.trim() };
    let escaped = html_escape(tooltip);
    format!("<span class='ship-type-icon ship-type-icon--{base}' role='img' aria-label='{escaped}' data-tooltip='{escaped}'></span>")
}

pub fn write_ship_type_icon_with_wiki(html: &mut String, icon_html: &str, ship_type_name: &str, is_npc: bool) {
    if icon_html.is_empty() {
        html.push_str("• ");
        return;
    }
    if is_npc {
        html.push_str(icon_html);
        return;
    }
    let wiki = euni_wiki_ship_page_url(ship_type_name);
    if wiki.is_empty() {
        html.push_str(icon_html);
        return;
    }
    html.push_str("<a target='_blank' rel='noopener noreferrer' href='");
    html.push_str(&html_escape(&wiki));
    html.push_str("'>");
    html.push_str(icon_html);
    html.push_str("</a>");
}

pub fn euni_wiki_ship_page_url(name: &str) -> String {
    if name.is_empty() || name == "Unknown ship" {
        return String::new();
    }
    let title = name.trim().replace(' ', "_");
    if title.is_empty() {
        return String::new();
    }
    // url.PathEscape leaves unreserved characters (-_.~) intact.
    const PATH_ESCAPE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    format!("https://wiki.eveuniversity.org/{}", percent_encoding::utf8_percent_encode(&title, PATH_ESCAPE))
}

pub fn zkill_asearch_url(character_id: i32, ship_type_id: i32) -> String {
    #[derive(serde::Serialize)]
    struct VictimRow<'a> {
        r#type: &'a str,
        id: i32,
    }
    #[derive(serde::Serialize)]
    struct Payload<'a> {
        buttons: Vec<&'a str>,
        victims: Vec<VictimRow<'a>>,
        #[serde(rename = "includeAssociates")]
        include_associates: bool,
    }
    let payload = Payload {
        buttons: vec![
            "alltime", "attackers-and", "either-aand", "victims-and", "sort-date", "sort-desc", "page1", "victimsonly",
        ],
        victims: vec![
            VictimRow { r#type: "shipID", id: ship_type_id },
            VictimRow { r#type: "characterID", id: character_id },
        ],
        include_associates: false,
    };
    match serde_json::to_string(&payload) {
        Ok(s) => format!("https://zkillboard.com/asearch/#{}", s.replace('"', "%22")),
        Err(_) => format!("https://zkillboard.com/character/{character_id}/losses/"),
    }
}

pub fn entity_militia_html(faction_id: i32, reference_short_name: &str) -> String {
    if reference_short_name.is_empty() {
        return String::new();
    }
    let Some(f) = faction_by_id(faction_id) else {
        return "<span class='militia-icon-placeholder'></span>".into();
    };
    let mut extra = "";
    if f.short_name == reference_short_name {
        extra = " militia-friendly";
    } else if let Some(reference) = faction_by_short(reference_short_name) {
        for eid in reference.enemies {
            if let Some(e) = faction_by_id(*eid) {
                if e.short_name == f.short_name {
                    extra = " militia-enemy";
                    break;
                }
            }
        }
    }
    format!(
        "<span class='militia-icon militia-icon--{}{extra}' data-militia='{}' data-tooltip='{}'></span>",
        f.short_name, f.short_name, f.name
    )
}

// --- Killmail rendering ---

pub struct RenderCtx<'a> {
    pub world: &'a World,
    pub cfg: &'a Config,
    pub character_names: HashMap<i32, String>,
    pub character_errors: HashMap<i32, String>,
}

fn time_ago_text(kill_time: &str) -> String {
    let Some(t) = parse_kill_time(kill_time) else { return "Error: Invalid killmail time".to_string() };
    let elapsed = crate::util::corpus_now_unix() - t;
    let days = elapsed / 86400;
    let hours = (elapsed % 86400) / 3600;
    let minutes = (elapsed % 3600) / 60;
    let mut text = String::new();
    if days > 0 { text.push_str(&format!("{days}d ")); }
    if hours > 0 { text.push_str(&format!("{hours}h ")); }
    if minutes > 0 { text.push_str(&format!("{minutes}m")); }
    if text.is_empty() { "Just now".to_string() } else { format!("{text} ago") }
}

pub fn render_killmail_html(
    html: &mut String,
    kill: &CachedKillmail,
    ctx: &RenderCtx,
    pilot_multi_system: Option<&HashSet<i32>>,
    systems_in_result: Option<&HashSet<i32>>,
    trade_hub: &str,
    faction_short_name: &str,
) {
    if parse_kill_time(&kill.killmail_time).is_none() {
        html.push_str("Error: Invalid killmail time");
        return;
    }
    let pilot_running = running_icon(ctx.cfg);
    html.push_str("<span class='kill-recency-text'>");
    html.push_str(&html_escape(&time_ago_text(&kill.killmail_time)));
    html.push_str("</span>");

    let victim_is_npc = kill.victim.character_id == 0;
    let (victim_type, victim_group) = if kill.victim.ship_type_id > 0 {
        let t = ctx.world.types.get(&kill.victim.ship_type_id).cloned().unwrap_or_else(|| "Unknown type".to_string());
        let g = ctx.world.type_to_group_name.get(&kill.victim.ship_type_id).cloned().unwrap_or_default();
        (t, g)
    } else {
        ("Structure/Other".to_string(), String::new())
    };
    if !victim_group.is_empty() {
        let icon = ship_type_icon_html_from_group(&victim_group, victim_is_npc);
        if !icon.is_empty() {
            write_ship_type_icon_with_wiki(html, &icon, &victim_type, victim_is_npc);
        }
    }
    html.push_str("<a target='_blank' rel='noopener noreferrer' href='https://zkillboard.com/kill/");
    html.push_str(&kill.killmail_id.to_string());
    html.push_str("/'><span class='ship-type-text'>");
    html.push_str(&html_escape(&victim_type));
    html.push_str("</span></a>");

    if let (Some(info), Some(dist)) = (&kill.stargate_info, kill.min_distance_to_stargate) {
        html.push_str(" (");
        let mut gate_name = info.destination_system_name.clone();
        if gate_name.is_empty() {
            gate_name = ctx.world.system_name(info.destination_system_id);
        }
        if !gate_name.is_empty() {
            if systems_in_result.map(|s| s.contains(&info.destination_system_id)).unwrap_or(false) {
                html.push_str("<a href='#system-");
                html.push_str(&info.destination_system_id.to_string());
                html.push_str("' class='stargate-system-link'><span class=\"stargate-system-name\">");
                html.push_str(&html_escape(&gate_name));
                html.push_str("</span></a>");
            } else {
                html.push_str("<span class=\"stargate-system-name\">");
                html.push_str(&html_escape(&gate_name));
                html.push_str("</span>");
            }
        } else {
            html.push_str("<span class=\"stargate-system-name\">System ");
            html.push_str(&info.destination_system_id.to_string());
            html.push_str("</span>");
        }
        html.push_str(" gate at ");
        let km = dist / 1000.0;
        if km < 1.0 {
            html.push_str(&format!("{dist:.0} m"));
        } else {
            html.push_str(&format!("{km:.1} km"));
        }
        html.push_str(")");
    }
    if let Some(dist) = kill.min_distance_to_station {
        html.push_str(" (<span class=\"stargate-system-name\">Station</span> at ");
        let km = dist / 1000.0;
        if km < 1.0 {
            html.push_str(&format!("{dist:.0} m"));
        } else {
            html.push_str(&format!("{km:.1} km"));
        }
        html.push_str(")");
    }

    let attacker_count = kill.attackers.len();
    html.push_str("<span class='attackers-section'>Attackers: ");
    let render_attacker = |html: &mut String, a: &crate::models::ESIAttacker| {
        let attacker_ship = ctx.world.types.get(&a.ship_type_id).cloned().unwrap_or_else(|| "Unknown ship".to_string());
        let attacker_group = ctx.world.type_to_group_name.get(&a.ship_type_id).cloned().unwrap_or_default();
        let weapon = ctx.world.types.get(&a.weapon_type_id).cloned().unwrap_or_else(|| "Unknown weapon".to_string());
        let attacker_is_npc = a.character_id == 0;
        let icon = ship_type_icon_html_from_group(&attacker_group, attacker_is_npc);
        html.push_str("<tr><td class='attacker-faction'>");
        html.push_str(&entity_militia_html(a.faction_id, faction_short_name));
        html.push_str("</td><td class='attacker-ship'>");
        write_ship_type_icon_with_wiki(html, &icon, &attacker_ship, attacker_is_npc);
        html.push_str("</td><td class='attacker-desc'>");
        if a.character_id != 0 {
            let pilot_id = a.character_id;
            let name = ctx.character_names.get(&pilot_id).cloned().unwrap_or_default();
            let (aria, pilot_name_attr, tooltip, unresolved) = if !name.is_empty() {
                (name.clone(), name.clone(), name.clone(), false)
            } else {
                let tooltip = ctx.character_errors.get(&pilot_id).cloned().unwrap_or_else(|| {
                    format!("Could not load pilot name from ESI (character ID {pilot_id})")
                });
                (tooltip.clone(), "Pilot".to_string(), tooltip, true)
            };
            let losses_url = if a.ship_type_id != 0 {
                zkill_asearch_url(pilot_id, a.ship_type_id)
            } else {
                format!("https://zkillboard.com/character/{pilot_id}/losses/")
            };
            let multi = pilot_multi_system.map(|m| m.contains(&pilot_id)).unwrap_or(false);
            if multi {
                html.push_str("<span class='pilot-multi-system'><a target='_blank' rel='noopener noreferrer' class='pilot-link' href='");
                html.push_str(&losses_url);
                write_pilot_link_attrs(html, &aria, &pilot_name_attr, &tooltip, unresolved, pilot_id);
                html.push_str("'><span><span class='ship-type-text'>");
                html.push_str(&html_escape(&attacker_ship));
                html.push_str("</span></span></a><span class='pilot-icon-wrap pilot-hide-systems-btn' data-character-id='");
                html.push_str(&pilot_id.to_string());
                html.push_str("' aria-pressed='false' title='Show only systems where this pilot appears' aria-label='Show only systems where this pilot appears as an attacker' role='button' tabindex='0'>");
                html.push_str(&pilot_running);
                html.push_str("</span></span>");
            } else {
                html.push_str("<a target='_blank' rel='noopener noreferrer' class='pilot-link' href='");
                html.push_str(&losses_url);
                write_pilot_link_attrs(html, &aria, &pilot_name_attr, &tooltip, unresolved, pilot_id);
                html.push_str("'><span><span class='ship-type-text'>");
                html.push_str(&html_escape(&attacker_ship));
                html.push_str("</span></span></a>");
            }
        } else {
            html.push_str("<span class='ship-type-text'>");
            html.push_str(&html_escape(&attacker_ship));
            html.push_str("</span>");
        }
        html.push_str(" with ");
        html.push_str(&html_escape(&weapon));
        html.push_str("</td></tr>");
    };
    if attacker_count > 5 {
        html.push_str(&attacker_count.to_string());
        html.push(' ');
        let unique_id = format!("attackers-{}-{}-{}", kill.killmail_id, parse_kill_time(&kill.killmail_time).unwrap_or(0), trade_hub);
        html.push_str("<span class='attackers-toggle' data-target='");
        html.push_str(&unique_id);
        html.push_str("' data-count='");
        html.push_str(&attacker_count.to_string());
        html.push_str("'>(show)</span><div class='attackers-list' id='");
        html.push_str(&unique_id);
        html.push_str("'><table class='attackers-table'>");
        for a in &kill.attackers {
            render_attacker(html, a);
        }
        html.push_str("</table></div>");
    } else {
        html.push_str(&attacker_count.to_string());
        html.push_str("<table class='attackers-table'>");
        for a in &kill.attackers {
            render_attacker(html, a);
        }
        html.push_str("</table>");
    }
    html.push_str("</span>");
}

fn write_pilot_link_attrs(html: &mut String, aria: &str, pilot_name: &str, tooltip: &str, unresolved: bool, character_id: i32) {
    html.push_str("' aria-label='");
    html.push_str(&html_escape(aria));
    html.push_str("' data-pilot-name='");
    html.push_str(&html_escape(pilot_name));
    html.push('\'');
    if unresolved {
        html.push_str(" data-pilot-unresolved='true'");
    }
    html.push_str(" data-character-id='");
    html.push_str(&character_id.to_string());
    html.push_str("' data-tooltip='");
    html.push_str(&html_escape(tooltip));
}

pub fn render_html_table_with_names(
    systems: &[SystemInRange],
    mode: &str,
    ctx: &RenderCtx,
    faction_short_name: &str,
    systems_with_kills_in: &HashMap<i32, Vec<CachedKillmail>>,
) -> String {
    let mut html = String::with_capacity(16 * 1024);
    html.push_str("<table id='result'><thead><tr>");
    let show_uedama = is_uedama_scout_live(ctx.world);
    let trade_hub_filter_icon = if mode == "near_trade_hubs" { filter_icon(ctx.cfg) } else { String::new() };
    if mode == "near_trade_hubs" {
        html.push_str("<th>System</th><th class='trade-hub-header'>Trade hub</th><th class='recency-header'><span class='tooltip-icon' data-tooltip='An estimated value indicates how old will be information about the recent kill when you arrive to the system. Calculated as a distance from trade hub + age of most recent kill in minutes.'>Recency\u{00A0}ⓘ</span></th><th class='range-header'><span class='tooltip-icon' data-tooltip='Shortest route (jump count) from the trade hub.'>Range\u{00A0}ⓘ</span></th><th>Notes</th>");
    } else if mode == "proximity" {
        html.push_str("<th>System</th><th class='recency-header'><span class='tooltip-icon' data-tooltip='An estimated value indicating how old the information about the recent kill will be when you arrive. Calculated as distance from your location + age of most recent kill in minutes. Lower values indicate fresher kills and/or closer systems.'>Recency\u{00A0}ⓘ</span></th><th class='range-header'><span class='tooltip-icon' data-tooltip='Shortest route (jump count) from your location.'>Range\u{00A0}ⓘ</span></th><th>Notes</th>");
    } else {
        html.push_str("<th>System</th><th class='range-header'><span class='tooltip-icon' data-tooltip='Shortest route (jump count).'>Range\u{00A0}ⓘ</span></th><th>Notes</th>");
    }
    html.push_str("</tr></thead><tbody>");

    let mut systems_with_kills = systems_with_kills_in.clone();
    if faction_short_name.is_empty() {
        systems_with_kills.retain(|_, kills| {
            kills.retain(|k| k.highsec_visible_for.is_empty());
            !kills.is_empty()
        });
    }

    // Pilots seen in more than one system in the current result set.
    let mut pilot_systems: HashMap<i32, HashSet<i32>> = HashMap::new();
    for sys in systems {
        for kill in &sys.recent_kills {
            let kill_sys = if kill.solar_system_id == 0 { sys.system_id } else { kill.solar_system_id };
            for a in &kill.attackers {
                if a.character_id == 0 {
                    continue;
                }
                pilot_systems.entry(a.character_id).or_default().insert(kill_sys);
            }
        }
    }
    let pilot_multi: HashSet<i32> = pilot_systems
        .into_iter()
        .filter(|(_, set)| set.len() > 1)
        .map(|(id, _)| id)
        .collect();
    let systems_in_result: HashSet<i32> = systems.iter().map(|s| s.system_id).collect();

    for system in systems {
        let mut visible_highsec: Vec<CachedKillmail> = Vec::new();
        if !faction_short_name.is_empty() {
            for hk in &system.highsec_kills {
                if hk
                    .highsec_visible_for
                    .split(',')
                    .any(|n| n.trim() == faction_short_name)
                {
                    visible_highsec.push(hk.clone());
                }
            }
        }
        if system.recent_kills.is_empty() && visible_highsec.is_empty() {
            continue;
        }
        let display_value = display_security_value(system.security);
        let mut display_formatted = format!("{display_value:.1}");
        if display_formatted == "-0.0" {
            display_formatted = "0.0".to_string();
        }
        let lawless = is_lawless_for_filter(ctx.world, system.system_id, display_value);
        let sec_cat = security_filter_band(display_value, lawless);

        html.push_str("<tr id='system-");
        html.push_str(&system.system_id.to_string());
        html.push_str("' data-system='");
        html.push_str(&system.system_id.to_string());
        if mode == "near_trade_hubs" {
            html.push_str("' data-trade-hub-row='");
            html.push_str(&html_escape(&system.trade_hub.to_lowercase()));
        }
        html.push_str("' data-sec='");
        html.push_str(sec_cat);
        if lawless {
            html.push_str("' data-lawless='true");
        }
        html.push_str("'>");

        // System cell
        html.push_str("<td data-label='System' data-security='");
        html.push_str(&display_formatted);
        html.push_str("'><div class='system-cell-name'><a href='https://zkillboard.com/system/");
        html.push_str(&system.system_id.to_string());
        html.push_str("/' target='_blank'");
        if is_primary_trade_hub(ctx.world, system.system_id) {
            html.push_str(" class='trade-hub' style='color: ");
            html.push_str(security_color(display_value));
            html.push_str("; font-weight: bold;'");
        }
        html.push_str(">");
        html.push_str(&html_escape(&system.name));
        html.push_str("</a> (");
        html.push_str("<span style='color: ");
        html.push_str(security_color(display_value));
        html.push_str(";'>");
        html.push_str(&display_formatted);
        html.push_str("</span>)");
        if lawless {
            html.push_str(" <span class='system-lawless-badge'>Lawless</span>");
        }
        if show_uedama && is_uedama_scout_monitored(&system.name) {
            html.push_str(" <a href='https://www.twitch.tv/uedamascout' target='_blank' rel='noopener noreferrer' class='system-twitch-link' title='Watch live on UedamaScout Twitch'>");
            html.push_str("<svg class='system-twitch-icon' viewBox='0 0 24 24' width='0.85em' height='0.85em' aria-hidden='true' focusable='false' role='presentation'><path fill='#9146FF' d='M3 2h18v13l-4 4h-3l-3 3v-3H7l-4-4V2zm2 2v10.2L7.8 17H11v1.8l1.8-1.8h3.4L19 14.2V4H5zm5 8V7h2v5h-2zm5 0V7h2v5h-2z'/></svg>");
            html.push_str("</a>");
        }
        html.push_str("</div><div class='system-cell-destination'>");
        let station_id = ctx.world.station_id_for_system(system.system_id);
        html.push_str("<button class='set-destination-btn' data-system-id='");
        html.push_str(&system.system_id.to_string());
        html.push_str("' data-system-name='");
        html.push_str(&html_escape(&system.name));
        if station_id > 0 {
            html.push_str("' data-station-id='");
            html.push_str(&station_id.to_string());
        }
        let mut route_contains_thera = system.via_thera
            || system.route.iter().any(|r| r.system_id == THERA_SYSTEM_ID)
            || !system.thera_info.is_empty();
        if route_contains_thera && !system.route.is_empty() {
            html.push_str("' data-via-thera='true' data-route-path='");
            let route_path_json = serde_json::to_string(&system.route.iter().map(|r| r.system_id).collect::<Vec<_>>())
                .unwrap_or_else(|_| "[]".to_string());
            html.push_str(&html_escape(&route_path_json));
        }
        html.push_str("' style='display: none; padding: 2px 8px; font-size: 0.85em; cursor: pointer;'>Set destination</button></div></td>");

        if mode == "near_trade_hubs" {
            html.push_str("<td data-label='Trade hub' data-trade-hub='");
            html.push_str(&html_escape(&system.trade_hub));
            html.push('\'');
            let hub_sys_id = trade_hub_system_id(ctx.world, &system.trade_hub);
            if hub_sys_id != 0 {
                if let Some(hs) = ctx.world.get_system(hub_sys_id) {
                    let hub_display = display_security_value(hs.security);
                    html.push_str(" style='color: ");
                    html.push_str(security_color(hub_display));
                    html.push_str(";'");
                }
            }
            html.push_str("><button type='button' class='trade-hub-filter-btn' data-trade-hub-filter='");
            html.push_str(&html_escape(&system.trade_hub));
            html.push_str("' aria-label='Filter by trade hub: ");
            html.push_str(&html_escape(&system.trade_hub));
            html.push_str("' title='Filter by this trade hub'>");
            html.push_str(&trade_hub_filter_icon);
            html.push_str("</button>");
            html.push_str(&html_escape(&system.trade_hub));
            html.push_str("</td>");
            html.push_str("<td data-label='Recency' data-recency='");
            html.push_str(&(system.weight as i64).to_string());
            html.push_str("'>");
            html.push_str(&(system.weight as i64).to_string());
            html.push_str("</td>");
        } else if mode == "proximity" {
            html.push_str("<td data-label='Recency' data-recency='");
            html.push_str(&(system.weight as i64).to_string());
            html.push_str("'>");
            html.push_str(&(system.weight as i64).to_string());
            html.push_str("</td>");
        }

        // Distance cell
        html.push_str("<td data-label='Range'>");
        let route_has_kills = system.route.iter().any(|rs| {
            rs.system_id != system.system_id
                && systems_with_kills.get(&rs.system_id).map(|k| !k.is_empty()).unwrap_or(false)
        });
        let thera_eol = system.thera_info.contains("EOL") || (ctx.world.mock_data && system.system_id == 30002440);
        let mut distance_span_class = String::from("distance-value");
        if thera_eol {
            distance_span_class.push_str(" thera-eol");
        }
        html.push_str("<span class='");
        html.push_str(&html_escape(&distance_span_class));
        html.push_str("'>");
        if route_has_kills {
            html.push_str("<span class='route-warning-sign' data-tooltip='The route\ncontains\ngatecamps'>⚠</span> ");
        }
        html.push_str(&system.dist.to_string());
        if !route_contains_thera {
            route_contains_thera = system.via_thera || !system.thera_info.is_empty();
        }
        let route_contains_zarzakh = system.route.iter().any(|r| r.system_id == ZARZAKH_SYSTEM_ID);
        let mut special_parts: Vec<String> = Vec::new();
        if route_contains_thera && system.trade_hub != "Thera" {
            special_parts.push("Thera".to_string());
        }
        if route_contains_thera && thera_eol {
            special_parts.push("EOL".to_string());
        }
        if route_contains_thera && !system.max_ship_size.is_empty() {
            special_parts.push(format!("max {}", html_escape(&system.max_ship_size)));
        }
        if route_contains_zarzakh && system.trade_hub != "Zarzakh" {
            special_parts.push("Zarzakh".to_string());
        }
        if !special_parts.is_empty() {
            html.push_str(" (");
            html.push_str(&special_parts.join(", "));
            html.push(')');
        }
        html.push_str("</span>");

        if !system.route.is_empty() {
            html.push_str("<div class='route-container'><div class='route-header'>Route</div><div class='route-list'>");
            let thera_inbound_system_id = system
                .route
                .iter()
                .position(|r| r.system_id == THERA_SYSTEM_ID)
                .and_then(|i| if i > 0 { Some(system.route[i - 1].system_id) } else { None })
                .unwrap_or(0);
            for (i, rs) in system.route.iter().enumerate() {
                let is_destination = rs.system_id == system.system_id;
                let has_kills = !is_destination
                    && systems_with_kills.get(&rs.system_id).map(|k| !k.is_empty()).unwrap_or(false);
                let in_result = systems_in_result.contains(&rs.system_id);
                html.push_str("<span class='route-system");
                if rs.system_id == THERA_SYSTEM_ID {
                    html.push_str(" thera-route");
                }
                if rs.system_id == ZARZAKH_SYSTEM_ID {
                    html.push_str(" zarzakh-route");
                }
                if has_kills {
                    html.push_str(" route-system-with-kills");
                }
                html.push_str("'>");
                let is_thera = rs.system_id == THERA_SYSTEM_ID;
                if is_thera {
                    html.push_str("<a href='https://zkillboard.com/system/31000005/' target='_blank' rel='noopener noreferrer' class='route-system-link' title='zKillboard – Thera kills'>");
                    html.push_str(&html_escape(&rs.system_name));
                    html.push_str("</a>");
                    if has_kills {
                        html.push_str(" <span class='route-warning-sign' data-tooltip='This system has recent kills'>⚠</span>");
                    }
                } else if has_kills && in_result {
                    html.push_str("<a href='#system-");
                    html.push_str(&rs.system_id.to_string());
                    html.push_str("' class='route-system-link' title='This system has recent kills - click to jump to it in the table'>");
                    html.push_str(&html_escape(&rs.system_name));
                    html.push_str("</a> <span class='route-warning-sign' data-tooltip='This system has recent kills – click to jump to it in the table'>⚠</span>");
                } else if has_kills {
                    html.push_str("<span class='route-system-link' title='This system has recent kills (not shown in current results)'>");
                    html.push_str(&html_escape(&rs.system_name));
                    html.push_str("</span> <span class='route-warning-sign' data-tooltip='This system has recent kills (not shown in current results)'>⚠</span>");
                } else {
                    html.push_str(&html_escape(&rs.system_name));
                }
                if rs.security_status != 0.0 {
                    let dv = display_security_value(rs.security_status);
                    let mut sf = format!("{dv:.1}");
                    if sf == "-0.0" {
                        sf = "0.0".to_string();
                    }
                    html.push_str(" (<span class='route-security-number' data-security='");
                    html.push_str(&sf);
                    html.push_str("'>");
                    html.push_str(&sf);
                    html.push_str("</span>)");
                }
                if rs.system_id == thera_inbound_system_id && !system.thera_inbound_signature.is_empty() {
                    html.push_str(" <span class='thera-sig'>(in: ");
                    html.push_str(&html_escape(&system.thera_inbound_signature));
                    html.push_str(")</span>");
                }
                if rs.system_id == THERA_SYSTEM_ID && !system.thera_outbound_signature.is_empty() {
                    html.push_str(" <span class='thera-sig'>(out: ");
                    html.push_str(&html_escape(&system.thera_outbound_signature));
                    html.push_str(")</span>");
                }
                html.push_str("</span>");
                if i < system.route.len() - 1 {
                    html.push_str("<span class='route-arrow'> → </span>");
                }
            }
            html.push_str("</div></div>");
        }
        html.push_str("</td>");

        // Notes / killmails
        html.push_str("<td data-label='Notes'><div class='killmail-container'>");
        if !system.recent_kills.is_empty() {
            let display_count = system.recent_kills.len().min(3);
            for i in 0..display_count {
                let kill = &system.recent_kills[i];
                html.push_str("<div class='killmail-row' data-order='");
                html.push_str(&i.to_string());
                html.push_str("' data-attacker-count='");
                html.push_str(&kill.attackers.len().to_string());
                html.push_str("'>");
                render_killmail_html(&mut html, kill, ctx, Some(&pilot_multi), Some(&systems_in_result), &system.trade_hub, faction_short_name);
                html.push_str("</div>");
            }
            if system.recent_kills.len() > 3 {
                let remaining = system.recent_kills.len() - 3;
                push_overflow_open(&mut html, remaining);
                for i in 3..system.recent_kills.len() {
                    let kill = &system.recent_kills[i];
                    html.push_str("<div class='killmail-row' data-order='");
                    html.push_str(&i.to_string());
                    html.push_str("' data-attacker-count='");
                    html.push_str(&kill.attackers.len().to_string());
                    html.push_str("'>");
                    render_killmail_html(&mut html, kill, ctx, Some(&pilot_multi), Some(&systems_in_result), &system.trade_hub, faction_short_name);
                    html.push_str("</div>");
                }
                html.push_str("</details>");
            }
        }
        let count = visible_highsec.len();
        let initial = count.min(3);
        for i in 0..initial {
            let kill = &visible_highsec[i];
            html.push_str("<div class='killmail-row' data-source='highsec-station' data-visible-for='");
            html.push_str(&html_escape(&kill.highsec_visible_for));
            html.push_str("' data-order='");
            html.push_str(&(system.recent_kills.len() + i).to_string());
            html.push_str("' data-attacker-count='");
            html.push_str(&kill.attackers.len().to_string());
            html.push_str("'>");
            render_killmail_html(&mut html, kill, ctx, Some(&pilot_multi), Some(&systems_in_result), &system.trade_hub, faction_short_name);
            html.push_str("</div>");
        }
        if count > 3 {
            let remaining = count - 3;
            push_overflow_open(&mut html, remaining);
            for i in 3..count {
                let kill = &visible_highsec[i];
                html.push_str("<div class='killmail-row' data-source='highsec-station' data-visible-for='");
                html.push_str(&html_escape(&kill.highsec_visible_for));
                html.push_str("' data-order='");
                html.push_str(&(system.recent_kills.len() + i).to_string());
                html.push_str("' data-attacker-count='");
                html.push_str(&kill.attackers.len().to_string());
                html.push_str("'>");
                render_killmail_html(&mut html, kill, ctx, Some(&pilot_multi), Some(&systems_in_result), &system.trade_hub, faction_short_name);
                html.push_str("</div>");
            }
            html.push_str("</details>");
        }
        html.push_str("</div></td></tr>");
    }
    html.push_str("</tbody></table>");
    html
}

fn push_overflow_open(html: &mut String, remaining: usize) {
    html.push_str("<details class='killmail-overflow'><summary><span class='killmail-overflow-show'>Show ");
    html.push_str(&remaining.to_string());
    html.push_str(" more kill");
    if remaining != 1 {
        html.push('s');
    }
    html.push_str("</span><span class='killmail-overflow-hide'>Hide ");
    html.push_str(&remaining.to_string());
    html.push_str(" more kill");
    if remaining != 1 {
        html.push('s');
    }
    html.push_str("</span></summary>");
}

pub fn render_thera_camps_html_with_names(
    camp_kills: &[CachedKillmail],
    ctx: &RenderCtx,
) -> String {
    if camp_kills.is_empty() {
        return String::new();
    }
    let mut html = String::new();
    html.push_str("<div id='thera-camps-container' class='thera-camps-collapsible thera-camps-collapsed'><h3 class='thera-camps-header'><span class='toggle-icon'>▼</span><span class='thera-camps-warning-icon'>⚠</span><span>Possible camps in Thera</span></h3><div class='thera-camps-content'><div class='killmail-container'>");
    for (i, kill) in camp_kills.iter().take(10).enumerate() {
        html.push_str("<div class='killmail-row' data-order='");
        html.push_str(&i.to_string());
        html.push_str("'>");
        render_killmail_html(&mut html, kill, ctx, None, None, "", "");
        html.push_str("</div>");
    }
    html.push_str("</div></div></div>");
    html
}

pub fn render_index_template(
    assets: &RenderAssets,
    jump_clone_body: &str,
    initial_table: &str,
    nullsec_label: &str,
    lowsec_label: &str,
    donate_url: &str,
    donate_text: &str,
    container_tag: &str,
    auth_base64: &str,
    trade_hub_filter_css: &str,
) -> Option<String> {
    let template = std::fs::read_to_string(assets.static_dir.join("index.html")).ok()?;
    let filter_icon_html = {
        // Standalone filter icon is required in the index template.
        std::fs::read_to_string(assets.static_dir.join("images/filter.svg"))
            .map(|s| svg_with_class(&s, "class='pilot-filter-icon' width='0.75em' height='0.75em' aria-hidden='true' focusable='false' role='presentation'"))
            .unwrap_or_default()
    };
    let mut out = template;
    // Resolve the single conditional block before simple substitutions.
    let start = out.find("[[if and .DonateURL .DonateText]]");
    if let Some(s) = start {
        let Some(end_marker) = out[s..].find("[[end]]") else {
            return None;
        };
        let end = s + end_marker;
        let block = out[s..end].to_string();
        let inner = block.trim_start_matches("[[if and .DonateURL .DonateText]]");
        let replacement = if !donate_url.is_empty() && !donate_text.is_empty() {
            inner.replace("[[.DonateURL]]", &html_escape(donate_url)).replace("[[.DonateText]]", &html_escape(donate_text))
        } else {
            String::new()
        };
        out.replace_range(s..end + "[[end]]".len(), &replacement);
    }
    let pairs: [(&str, &str); 17] = [
        ("[[.AppJS]]", &assets.app_js),
        ("[[.AuthBase64]]", auth_base64),
        ("[[.ContainerTag]]", container_tag),
        ("[[.FilterIconHTML]]", &filter_icon_html),
        ("[[.InitialTableHTML]]", initial_table),
        ("[[.JumpCloneTableBody]]", jump_clone_body),
        ("[[.LoginImageLargeDataURI]]", &assets.login_large),
        ("[[.LoginImageSmallDataURI]]", &assets.login_small),
        ("[[.LowsecFilterLabel]]", lowsec_label),
        ("[[.MilitiaIconsStyle]]", &assets.militia_icons_style),
        ("[[.NullsecFilterLabel]]", nullsec_label),
        ("[[.PageStyles]]", &assets.page_styles),
        ("[[.PilotRunningIconHTML]]", &running_icon_static()),
        ("[[.PilotStandingIconHTML]]", &standing_icon_static()),
        ("[[.ShipIconsStyle]]", &assets.ship_icons_style),
        ("[[.DonateText]]", donate_text),
        ("[[.TradeHubFilterCSS]]", trade_hub_filter_css),
    ];
    for (k, v) in pairs {
        out = out.replace(k, v);
    }
    Some(out)
}

// The index template needs the icons without a Config handle; the server sets these
// once during startup through this cell.
static RUNNING_ICON_CACHE: OnceLock<String> = OnceLock::new();
static STANDING_ICON_CACHE: OnceLock<String> = OnceLock::new();

pub fn prime_index_icons(cfg: &Config) {
    let _ = RUNNING_ICON_CACHE.set(running_icon(cfg));
    let _ = STANDING_ICON_CACHE.set(standing_icon(cfg));
}
fn running_icon_static() -> String {
    RUNNING_ICON_CACHE.get().cloned().unwrap_or_default()
}
fn standing_icon_static() -> String {
    STANDING_ICON_CACHE.get().cloned().unwrap_or_default()
}
