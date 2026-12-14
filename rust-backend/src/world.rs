use crate::config::Config;
use crate::models::{JumpCloneStation, StationSde, System, TradeHub};
use crate::util::distance;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

pub const POCHVEN_REGION_ID: i32 = 10000070;
pub const MAX_STATION_DISTANCE: f64 = 1_000_000.0;
pub const THERA_STATION_IDS: [i32; 4] = [60015148, 60015149, 60015150, 60015151];
pub const THERA_CAMP_MIN_DISTANCE_FROM_STATION: f64 = 10_000_000.0;

#[derive(Clone, Debug)]
pub struct Faction {
    pub id: i32,
    pub name: &'static str,
    pub short_name: &'static str,
    pub enemies: &'static [i32],
}

pub const FACTIONS: [Faction; 6] = [
    Faction { id: 500001, name: "Caldari", short_name: "caldari", enemies: &[500004, 500010] },
    Faction { id: 500004, name: "Gallente", short_name: "gallente", enemies: &[500001, 500010] },
    Faction { id: 500003, name: "Amarr", short_name: "amarr", enemies: &[500002, 500011] },
    Faction { id: 500002, name: "Minmatar", short_name: "minmatar", enemies: &[500003, 500011] },
    Faction { id: 500010, name: "Guristas", short_name: "guristas", enemies: &[500001, 500004] },
    Faction { id: 500011, name: "Angels", short_name: "angels", enemies: &[500003, 500002] },
];

pub fn faction_by_id(id: i32) -> Option<&'static Faction> {
    FACTIONS.iter().find(|f| f.id == id)
}
pub fn faction_by_short(name: &str) -> Option<&'static Faction> {
    FACTIONS.iter().find(|f| f.short_name == name)
}
pub fn is_militia_faction(id: i32) -> bool {
    faction_by_id(id).is_some()
}

#[derive(Clone, Debug, Default)]
pub struct CharacterNameEntry {
    pub name: String,
    pub err_msg: String,
    pub expiry: i64,
    pub etag: String,
}

pub struct SystemIndex {
    pub systems: Vec<Arc<System>>,
    pub by_id: HashMap<i32, usize>,
}

pub struct World {
    index: RwLock<Arc<SystemIndex>>,
    pub stations_by_id: HashMap<i32, StationSde>,
    pub system_stations: HashMap<i32, Vec<i32>>,
    pub types: HashMap<i32, String>,
    pub type_to_group_name: HashMap<i32, String>,
    pub type_to_group_id: HashMap<i32, i32>,
    pub item_groups: HashMap<String, String>,
    pub group_categories: HashMap<i32, i32>,
    pub trade_hubs: Vec<TradeHub>,
    pub jump_clone_stations: Vec<JumpCloneStation>,
    pub lawless: RwLock<HashMap<i32, bool>>,
    pub lawless_available: std::sync::atomic::AtomicBool,
    pub character_cache: RwLock<HashMap<i32, CharacterNameEntry>>,
    pub mock_data: bool,
    pub user_agent: String,
}

impl World {
    pub fn new(cfg: &Config, systems: Vec<System>) -> Self {
        let index = Arc::new(build_system_index(systems));
        Self {
            index: RwLock::new(index),
            stations_by_id: HashMap::new(),
            system_stations: HashMap::new(),
            types: HashMap::new(),
            type_to_group_name: HashMap::new(),
            type_to_group_id: HashMap::new(),
            item_groups: HashMap::new(),
            group_categories: HashMap::new(),
            trade_hubs: Vec::new(),
            jump_clone_stations: Vec::new(),
            lawless: RwLock::new(HashMap::new()),
            lawless_available: std::sync::atomic::AtomicBool::new(false),
            character_cache: RwLock::new(HashMap::new()),
            mock_data: cfg.mock_data || cfg.bench_mock_names,
            user_agent: cfg.user_agent.clone(),
        }
    }

    pub fn snapshot(&self) -> Arc<SystemIndex> {
        self.index.read().unwrap().clone()
    }

    pub fn systems_len(&self) -> usize {
        self.index.read().unwrap().systems.len()
    }

    /// Atomically replace the systems snapshot after an SDE stargate refresh.
    pub fn replace_systems(&self, systems: Vec<System>) {
        *self.index.write().unwrap() = Arc::new(build_system_index(systems));
    }

    pub fn get_system(&self, id: i32) -> Option<Arc<System>> {
        let index = self.index.read().unwrap().clone();
        index.by_id.get(&id).and_then(|&i| index.systems.get(i).cloned())
    }

    pub fn system_name(&self, id: i32) -> String {
        self.get_system(id).map(|s| s.system_name.clone()).unwrap_or_default()
    }

    pub fn system_id_by_name(&self, name: &str) -> i32 {
        self.snapshot()
            .systems
            .iter()
            .find(|s| s.system_name.eq_ignore_ascii_case(name))
            .map(|s| s.system_id)
            .unwrap_or(0)
    }

    pub fn is_pochven(&self, system_id: i32) -> bool {
        self.get_system(system_id).map(|s| s.region_id == POCHVEN_REGION_ID).unwrap_or(false)
    }

    pub fn is_lowsec_or_nullsec(&self, system_id: i32) -> bool {
        self.get_system(system_id).map(|s| s.security < 0.45).unwrap_or(false)
    }

    pub fn is_lawless(&self, system_id: i32) -> bool {
        self.lawless.read().unwrap().get(&system_id).copied().unwrap_or(false)
    }

    /// Replace the lawless set and report whether it actually changed.
    pub fn set_lawless(&self, next: HashMap<i32, bool>) -> bool {
        let mut cur = self.lawless.write().unwrap();
        let changed = cur.len() != next.len() || next.keys().any(|k| !cur.contains_key(k));
        *cur = next;
        changed
    }

    pub fn set_lawless_available(&self, v: bool) {
        self.lawless_available.store(v, std::sync::atomic::Ordering::Release);
    }

    pub fn install_stations(&mut self, stations: Vec<StationSde>) {
        let mut by_id = HashMap::with_capacity(stations.len());
        let mut by_system: HashMap<i32, Vec<i32>> = HashMap::new();
        for s in stations {
            by_system.entry(s.system_id).or_default().push(s.station_id);
            by_id.insert(s.station_id, s);
        }
        self.stations_by_id = by_id;
        self.system_stations = by_system;
    }

    pub fn find_nearest_station_distance(&self, system_id: i32, kill_pos: [f64; 3]) -> (f64, String, i32) {
        let Some(ids) = self.system_stations.get(&system_id) else {
            return (0.0, String::new(), 0);
        };
        let mut min_dist = f64::MAX;
        let mut nearest_name = String::new();
        let mut nearest_id = 0;
        for sid in ids {
            if let Some(s) = self.stations_by_id.get(sid) {
                let d = distance(kill_pos, s.position);
                if d < min_dist {
                    min_dist = d;
                    nearest_name = s.name.clone();
                    nearest_id = s.station_id;
                }
            }
        }
        if min_dist > MAX_STATION_DISTANCE {
            return (0.0, String::new(), 0);
        }
        (min_dist, nearest_name, nearest_id)
    }

    pub fn station_id_for_system(&self, system_id: i32) -> i32 {
        self.system_stations
            .get(&system_id)
            .and_then(|v| v.first().copied())
            .unwrap_or(0)
    }

    pub fn station_id_by_name(&self, system_id: i32, station_name: &str) -> i32 {
        if station_name.is_empty() {
            return 0;
        }
        for hub in &self.trade_hubs {
            if hub.station_name == station_name && hub.station_id > 0 {
                return hub.station_id;
            }
        }
        for jc in &self.jump_clone_stations {
            if jc.name == station_name && jc.station_id > 0 {
                return jc.station_id;
            }
        }
        if let Some(ids) = self.system_stations.get(&system_id) {
            for sid in ids {
                if let Some(s) = self.stations_by_id.get(sid) {
                    if s.name.eq_ignore_ascii_case(station_name) {
                        return s.station_id;
                    }
                }
            }
        }
        0
    }

    pub fn verify_station_id(&self, station_id: i32) -> Option<&StationSde> {
        self.stations_by_id.get(&station_id)
    }

    pub fn thera_station_positions(&self) -> Vec<[f64; 3]> {
        THERA_STATION_IDS
            .iter()
            .map(|sid| self.stations_by_id.get(sid).map(|s| s.position).unwrap_or([0.0, 0.0, 0.0]))
            .collect()
    }

    pub fn get_stargate_info(&self, system_id: i32, location_id: i32) -> Option<crate::models::StargateInfo> {
        let system = self.get_system(system_id)?;
        let gate = system.stargates.iter().find(|g| g.id == location_id)?;
        let dest = gate.destination_stargate_id;
        Some(crate::models::StargateInfo {
            stargate_id: gate.id,
            destination_system_id: dest,
            destination_system_name: self.get_system(dest).map(|s| s.system_name.clone()).unwrap_or_default(),
        })
    }

    pub fn get_kill_position_and_distance(
        &self,
        system_id: i32,
        location_id: i32,
        victim_pos: Option<[f64; 3]>,
    ) -> Option<([f64; 3], f64, bool, Option<crate::models::StargateInfo>)> {
        let system = self.get_system(system_id)?;
        let kill_pos = victim_pos?;
        let gate = system.stargates.iter().find(|g| g.id == location_id)?;
        if gate.position[0] == 0.0 && gate.position[1] == 0.0 && gate.position[2] == 0.0 {
            return Some((kill_pos, 0.0, false, None));
        }
        let d = distance(kill_pos, gate.position);
        let within = d <= 1_000_000.0;
        Some((kill_pos, d, within, self.get_stargate_info(system_id, location_id)))
    }

    // --- Militia helpers ---

    pub fn killmail_has_opposing_militia(&self, kill: &crate::models::CachedKillmail) -> bool {
        let mut factions = std::collections::HashSet::new();
        if is_militia_faction(kill.victim.faction_id) {
            factions.insert(kill.victim.faction_id);
        }
        for a in &kill.attackers {
            if is_militia_faction(a.faction_id) {
                factions.insert(a.faction_id);
            }
        }
        for fid in &factions {
            if let Some(f) = faction_by_id(*fid) {
                for e in f.enemies {
                    if factions.contains(e) {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn killmail_has_enemy_of_faction(&self, kill: &crate::models::CachedKillmail, faction_id: i32) -> bool {
        let Some(f) = faction_by_id(faction_id) else { return false };
        kill.attackers
            .iter()
            .any(|a| f.enemies.contains(&a.faction_id))
    }

    pub fn faction_short_names_for_kill(&self, kill: &crate::models::CachedKillmail) -> String {
        let mut names = Vec::new();
        for f in &FACTIONS {
            if self.killmail_has_enemy_of_faction(kill, f.id) {
                names.push(f.short_name);
            }
        }
        names.join(",")
    }

    pub fn has_only_npcs(kill: &crate::models::CachedKillmail) -> bool {
        if kill.attackers.is_empty() {
            return false;
        }
        kill.attackers.iter().all(|a| a.character_id == 0)
    }

    // --- Character names ---

    pub fn resolve_character_names(&self, ids: &[i32]) -> (HashMap<i32, String>, HashMap<i32, String>) {
        if self.mock_data {
            let mut names = HashMap::new();
            for id in ids {
                if *id != 0 {
                    names.insert(*id, format!("Mock Pilot {id}"));
                }
            }
            return (names, HashMap::new());
        }
        let mut need = Vec::new();
        {
            let cache = self.character_cache.read().unwrap();
            let mut seen = std::collections::HashSet::new();
            for id in ids {
                if *id == 0 || !seen.insert(*id) {
                    continue;
                }
                let fresh = cache.get(id).map(|e| e.expiry > crate::util::now_unix()).unwrap_or(false);
                if !fresh {
                    need.push(*id);
                }
            }
        }
        // Fetch missing names one at a time. Low concurrency mirrors the Go client's
        // 2-request semaphore without complicating the port.
        if !need.is_empty() {
            let client = reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .ok();
            if let Some(client) = client {
                for (i, id) in need.iter().enumerate() {
                    if i > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(180));
                    }
                    let url = format!("https://esi.evetech.net/characters/{id}/?datasource=tranquility");
                    let resp = client
                        .get(&url)
                        .header("User-Agent", &self.user_agent)
                        .header("X-User-Agent", &self.user_agent)
                        .send();
                    let entry = match resp {
                        Ok(r) if r.status().is_success() => {
                            let etag = r.headers().get("ETag").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                            match r.json::<serde_json::Value>() {
                                Ok(v) => CharacterNameEntry {
                                    name: v.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                                    err_msg: String::new(),
                                    expiry: crate::util::now_unix() + 3600,
                                    etag,
                                },
                                Err(_) => CharacterNameEntry {
                                    err_msg: format!("Could not load pilot name from ESI (character ID {id})"),
                                    expiry: crate::util::now_unix() + 300,
                                    ..Default::default()
                                },
                            }
                        }
                        _ => CharacterNameEntry {
                            err_msg: format!("Could not load pilot name from ESI (character ID {id})"),
                            expiry: crate::util::now_unix() + 300,
                            ..Default::default()
                        },
                    };
                    let mut cache = self.character_cache.write().unwrap();
                    if cache.len() > 50_000 {
                        let now = crate::util::now_unix();
                        cache.retain(|_, e| e.expiry > now);
                    }
                    cache.insert(*id, entry);
                }
            }
        }
        let cache = self.character_cache.read().unwrap();
        let mut out = HashMap::new();
        let mut errs = HashMap::new();
        for id in ids {
            if *id == 0 {
                continue;
            }
            if let Some(e) = cache.get(id) {
                out.insert(*id, e.name.clone());
                if e.name.is_empty() {
                    errs.insert(
                        *id,
                        if e.err_msg.is_empty() {
                            format!("Could not load pilot name from ESI (character ID {id})")
                        } else {
                            e.err_msg.clone()
                        },
                    );
                }
            }
        }
        (out, errs)
    }
}


fn build_system_index(systems: Vec<System>) -> SystemIndex {
    let systems: Vec<Arc<System>> = systems.into_iter().map(Arc::new).collect();
    let mut by_id = HashMap::with_capacity(systems.len());
    for (i, s) in systems.iter().enumerate() {
        by_id.insert(s.system_id, i);
    }
    SystemIndex { systems, by_id }
}

/// Stable digest of every system's stargate links, independent of gate order.
pub fn stargate_layout_fingerprint(systems: &[System]) -> String {
    stargate_layout_fingerprint_iter(systems.iter())
}

pub fn stargate_layout_fingerprint_iter<'a, I: Iterator<Item = &'a System>>(iter: I) -> String {
    use sha2::{Digest, Sha256};
    let mut sorted: Vec<&System> = iter.filter(|s| !s.stargates.is_empty()).collect();
    sorted.sort_by_key(|s| s.system_id);
    let mut h = Sha256::new();
    let mut buf = String::new();
    for sys in sorted {
        let mut gates = sys.stargates.clone();
        gates.sort_by_key(|g| (g.id, g.destination_stargate_id));
        buf.clear();
        use std::fmt::Write;
        let _ = write!(buf, "{}:", sys.system_id);
        for g in gates {
            let _ = write!(buf, "{}>{},", g.id, g.destination_stargate_id);
        }
        buf.push(';');
        h.update(buf.as_bytes());
    }
    format!("{:x}", h.finalize())
}
