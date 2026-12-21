use crate::cache::KillCache;
use crate::config::Config;
use crate::metrics::Metrics;
use crate::precalc::{merge_highsec_kills, Precalc};
use crate::proximity::ProximityCache;
use crate::render::{
    build_assets, get_hubs_closest_jump_clones_data, prime_index_icons, render_html_table_with_names,
    render_jump_clone_table_html, render_thera_camps_html_with_names, render_trade_hub_filter_css,
    RenderAssets, RenderCtx,
};
use crate::route::RouteFinder;
use crate::sde;
use crate::util::now_unix;
use crate::world::World;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

pub const ALL_FACTIONS: [&str; 7] = ["", "caldari", "gallente", "amarr", "minmatar", "guristas", "angels"];

pub struct CachedIndex {
    pub html: Vec<u8>,
    pub etag: String,
    pub last_modified: i64,
}

pub struct ReadyTables {
    pub near_by_faction: RwLock<HashMap<String, String>>,
    pub thera_camps: RwLock<String>,
    pub index_cache: RwLock<Option<CachedIndex>>,
    pub dirty: AtomicBool,
    pub last_rebuild: Mutex<i64>,
    pub build_lock: Mutex<()>,
}

impl ReadyTables {
    fn new() -> Self {
        Self {
            near_by_faction: RwLock::new(HashMap::new()),
            thera_camps: RwLock::new(String::new()),
            index_cache: RwLock::new(None),
            dirty: AtomicBool::new(true),
            last_rebuild: Mutex::new(0),
            build_lock: Mutex::new(()),
        }
    }
}

pub struct AppState {
    pub cfg: Config,
    pub world: Arc<World>,
    pub route: Arc<RouteFinder>,
    pub precalc: Arc<Precalc>,
    pub proximity: Arc<ProximityCache>,
    pub cache: Arc<KillCache>,
    pub assets: RenderAssets,
    pub metrics: Arc<Metrics>,
    pub ready: ReadyTables,
    pub start_time: i64,
    pub sessions: RwLock<HashMap<String, crate::auth::SsoSession>>,
    pub states: RwLock<HashMap<String, i64>>,
    pub cors_allowed: RwLock<Vec<String>>,
}

impl AppState {
    pub fn new(
        cfg: Config,
        world: Arc<World>,
        route: Arc<RouteFinder>,
        precalc: Arc<Precalc>,
        proximity: Arc<ProximityCache>,
        cache: Arc<KillCache>,
    ) -> Arc<Self> {
        prime_index_icons(&cfg);
        let assets = build_assets(&cfg);
        let mut cors = vec![crate::auth::normalize_origin(&cfg.sso_frontend_url)];
        cors.extend(cfg.cors_allowed_origins.iter().map(|o| crate::auth::normalize_origin(o)));
        cors.retain(|s| !s.is_empty());
        let state = Arc::new(Self {
            cfg,
            world,
            route,
            precalc,
            proximity,
            cache,
            assets,
            metrics: Arc::new(Metrics::new()),
            ready: ReadyTables::new(),
            start_time: now_unix(),
            sessions: RwLock::new(HashMap::new()),
            states: RwLock::new(HashMap::new()),
            cors_allowed: RwLock::new(cors),
        });
        state
    }

    /// Re-check the SDE stargate tables and rebuild routing data when they changed.
    pub fn refresh_stargate_layout(&self) -> Result<bool, String> {
        let new_systems = sde::refresh_systems_from_sde(&self.cfg, &self.cfg.user_agent)?;
        if new_systems.is_empty() {
            return Err("SDE refresh returned no systems".to_string());
        }
        let snapshot = self.world.snapshot();
        let old_fp = crate::world::stargate_layout_fingerprint_iter(snapshot.systems.iter().map(|s| s.as_ref()));
        let new_fp = crate::world::stargate_layout_fingerprint(&new_systems);
        if old_fp == new_fp {
            return Ok(false);
        }
        self.route.rebuild_graph(&new_systems);
        self.world.replace_systems(new_systems.clone());
        self.proximity.clear();
        self.recalc_from_cache();
        // Keep the generated systems file (served by /api/systems.json) in sync.
        if let Ok(data) = serde_json::to_vec(&new_systems) {
            let path = self.cfg.generated_dir.join("systems.json");
            let tmp = self.cfg.generated_dir.join("systems.json.tmp");
            if std::fs::write(&tmp, data).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        Ok(true)
    }

    pub fn recalc_from_cache(&self) {
        let kills = self.cache.get_recent_kills();
        self.precalc.rebuild(&self.world, &self.route, &self.proximity, &kills);
        self.invalidate_index_cache();
    }

    /// Drop expired OAuth states and sessions that passed the cookie lifetime.
    pub fn prune_auth_state(&self) {
        let now = now_unix();
        self.states.write().unwrap().retain(|_, exp| *exp > now);
        self.sessions
            .write()
            .unwrap()
            .retain(|_, s| s.created_at + crate::auth::SESSION_TIMEOUT > now);
    }

    pub fn invalidate_index_cache(&self) {
        self.ready.dirty.store(true, Ordering::Release);
        *self.ready.index_cache.write().unwrap() = None;
    }

    pub fn rebuild_ready_if_dirty(&self) {
        if !self.ready.dirty.load(Ordering::Acquire) {
            return;
        }
        let _build_guard = self.ready.build_lock.lock().unwrap();
        if !self.ready.dirty.load(Ordering::Acquire) {
            return;
        }
        // Build outside the flag, then publish atomically.
        let mut result = self.precalc.get_near_trade_hubs_result(&self.world, &self.route);
        merge_highsec_kills(&mut result, &self.precalc, &self.world, &self.route, &self.proximity);
        result.sort_by(|a, b| a.weight.partial_cmp(&b.weight).unwrap_or(std::cmp::Ordering::Equal));
        let camp_kills = self.precalc.get_thera_camp_kills(&self.world);
        let systems_with_kills = self.precalc.get_systems_with_precalculated_kills(&self.world);

        let mut ids: Vec<i32> = Vec::new();
        for s in &result {
            for kill in s.recent_kills.iter().take(3) {
                for a in &kill.attackers {
                    if a.character_id != 0 {
                        ids.push(a.character_id);
                    }
                }
            }
        }
        for kill in camp_kills.iter().take(10) {
            for a in &kill.attackers {
                if a.character_id != 0 {
                    ids.push(a.character_id);
                }
            }
        }
        let (names, errors) = self.world.resolve_character_names(&ids);
        let ctx = RenderCtx {
            world: &self.world,
            cfg: &self.cfg,
            character_names: names.clone(),
            character_errors: errors.clone(),
        };
        let mut by_faction = HashMap::with_capacity(ALL_FACTIONS.len());
        for f in ALL_FACTIONS {
            by_faction.insert(
                f.to_string(),
                render_html_table_with_names(&result, "near_trade_hubs", &ctx, f, &systems_with_kills),
            );
        }
        let camps = render_thera_camps_html_with_names(&camp_kills, &ctx);
        *self.ready.near_by_faction.write().unwrap() = by_faction;
        *self.ready.thera_camps.write().unwrap() = camps;
        self.ready.dirty.store(false, Ordering::Release);
        *self.ready.last_rebuild.lock().unwrap() = now_unix();
        *self.ready.index_cache.write().unwrap() = None;
    }

    pub fn near_html_for(&self, faction: &str) -> String {
        let by = self.ready.near_by_faction.read().unwrap();
        by.get(faction)
            .filter(|s| !s.is_empty())
            .or_else(|| by.get(""))
            .cloned()
            .unwrap_or_default()
    }

    pub fn initial_index_parts(&self, faction: &str) -> (String, String) {
        let camps = self.ready.thera_camps.read().unwrap().clone();
        let near = self.near_html_for(faction);
        let mut initial = camps;
        if !near.is_empty() {
            initial.push_str("<div id=\"result-container\" data-nosnippet><div id=\"hubs-jump-clones-loading\" class=\"hubs-jump-clones-loading\">Loading…</div>");
            initial.push_str(&near);
            initial.push_str("<span id=\"table-loaded\"></span>");
            initial.push_str(CCP_FOOTER);
            initial.push_str("</div>");
        } else {
            initial.push_str("<div id=\"result-container\" data-nosnippet><div id=\"hubs-jump-clones-loading\" class=\"hubs-jump-clones-loading\">Loading…</div>");
            initial.push_str(CCP_FOOTER);
            initial.push_str("</div>");
        }
        let jump = render_jump_clone_table_html(&self.world, &self.route);
        (jump, initial)
    }

    pub fn trade_hub_filter_css(&self) -> String {
        render_trade_hub_filter_css(&self.world, &self.route)
    }

    pub fn hubs_rows(&self) -> Vec<crate::render::HubClosestStationRow> {
        get_hubs_closest_jump_clones_data(&self.world, &self.route)
    }
}

pub const CCP_FOOTER: &str = "<footer id=\"ccp-disclaimer\">EVE Online and the EVE logo are registered trademarks of CCP hf. All rights are reserved worldwide. All other trademarks are the property of their respective owners. EVE Online, the EVE logo, EVE and all associated logos and designs are the intellectual property of CCP hf. All artwork, screenshots, characters, vehicles, storylines, world facts or other recognizable features of the intellectual property relating to these trademarks are likewise the intellectual property of CCP hf. CCP hf. has granted permission to Eve PvP Radar to use EVE Online and all associated logos and designs for promotional and informational purposes on its website but does not endorse, and is not in any way affiliated with, Eve PvP Radar. CCP is in no way responsible for the content on or functioning of this website, nor can it be liable for any damage arising from the use of this website.</footer>";

/// Load the complete backend data set: systems, stations, types, hubs, route graph.
pub fn load_world(cfg: &Config) -> Result<(Arc<World>, Arc<RouteFinder>), String> {
    let systems = match sde::load_generated_systems(cfg) {
        Some(s) => s,
        None => sde::load_systems_from_sde(cfg)?,
    };
    let route = RouteFinder::new(&systems, &cfg.user_agent);
    let mut world = World::new(cfg, systems);
    world.item_groups = sde::load_groups(cfg);
    world.group_categories = sde::load_group_categories(cfg);
    world.types = sde::load_types(cfg);
    world.type_to_group_id = sde::load_type_to_group(cfg);
    world.type_to_group_name = world
        .type_to_group_id
        .iter()
        .filter_map(|(tid, gid)| world.item_groups.get(&gid.to_string()).map(|name| (*tid, name.clone())))
        .collect();
    let stations = sde::load_stations(cfg);
    world.install_stations(stations);
    world.trade_hubs = load_trade_hubs(cfg);
    world.jump_clone_stations = load_jump_clones(cfg, &world);
    Ok((Arc::new(world), route))
}

fn load_trade_hubs(cfg: &Config) -> Vec<crate::models::TradeHub> {
    let p = cfg.data_dir.join("qualified_trade_hubs.json");
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn load_jump_clones(cfg: &Config, world: &World) -> Vec<crate::models::JumpCloneStation> {
    #[derive(serde::Deserialize)]
    struct Rec {
        #[serde(default)]
        name: String,
        #[serde(default)]
        station_id: i32,
        #[serde(default)]
        system_id: i32,
        #[serde(default)]
        system_name: String,
    }
    let p = cfg.data_dir.join("jump_clone_stations.json");
    let recs: Vec<Rec> = std::fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let mut out = Vec::new();
    for r in recs {
        if r.station_id == 0 {
            continue;
        }
        let (mut sid, mut sname) = (r.system_id, r.system_name);
        if sid == 0 || sname.is_empty() {
            let Some(first) = r.name.split_whitespace().next() else { continue };
            sid = world.system_id_by_name(first);
            if sid == 0 {
                continue;
            }
            sname = world.system_name(sid);
        }
        out.push(crate::models::JumpCloneStation {
            name: r.name,
            station_id: r.station_id,
            system_id: sid,
            system_name: sname,
        });
    }
    out
}
