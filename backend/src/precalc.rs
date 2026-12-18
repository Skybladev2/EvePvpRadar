use crate::models::{CachedKillmail, ESIAttacker, ESIVictim, EveScoutSystem, StargateInfo, SystemInRange};
use crate::proximity::{get_proximity_route, ProximityCache};
use crate::route::{RouteFinder, THERA_SYSTEM_ID};
use crate::util::{display_security, parse_kill_time};
use crate::world::World;
use std::collections::HashMap;
use std::sync::RwLock;

pub const NEAR_TRADE_HUBS_MAX_DISPLAY_JUMPS: i32 = 15;
const RETENTION_SECS: i64 = 3600;
const PRUNE_INTERVAL_SECS: i64 = 30;

#[derive(Clone, Debug, Default)]
pub struct PrecalculatedSystemData {
    pub system_id: i32,
    pub name: String,
    pub security: f64,
    pub dist: i32,
    pub via_thera: bool,
    pub thera_dist: i32,
    pub thera_info: String,
    pub max_ship_size: String,
    pub route: Vec<EveScoutSystem>,
    pub recent_kills: Vec<CachedKillmail>,
    pub trade_hub: String,
    pub weight: f64,
    pub last_updated: i64,
}

#[derive(Default)]
pub struct PrecalcData {
    pub systems_with_kills: HashMap<i32, Vec<CachedKillmail>>,
    pub highsec_station_kills: HashMap<i32, Vec<CachedKillmail>>,
    pub near_trade_hubs_mode: HashMap<String, PrecalculatedSystemData>,
    pub calculated_killmails: HashMap<i32, i64>,
    pub last_prune_at: i64,
}

pub struct Precalc {
    data: RwLock<PrecalcData>,
}

impl Precalc {
    pub fn new() -> Self {
        Self { data: RwLock::new(PrecalcData::default()) }
    }

    pub fn read<R>(&self, f: impl FnOnce(&PrecalcData) -> R) -> R {
        f(&self.data.read().unwrap())
    }

    pub fn systems_with_kills_snapshot(&self) -> HashMap<i32, Vec<CachedKillmail>> {
        self.data.read().unwrap().systems_with_kills.clone()
    }

    pub fn apply_killmail(&self, world: &World, route: &RouteFinder, cache: &ProximityCache, killmail_id: i32, kill: &CachedKillmail) {
        let mut data = self.data.write().unwrap();
        apply_killmail_to_data(&mut data, world, route, cache, killmail_id, kill);
    }

    pub fn rebuild(&self, world: &World, route: &RouteFinder, cache: &ProximityCache, kills: &[CachedKillmail]) {
        let mut data = PrecalcData::default();
        for k in kills {
            apply_killmail_to_data(&mut data, world, route, cache, k.killmail_id, k);
        }
        *self.data.write().unwrap() = data;
    }

    pub fn get_systems_with_precalculated_kills(&self, world: &World) -> HashMap<i32, Vec<CachedKillmail>> {
        let data = self.data.read().unwrap();
        let now = crate::util::corpus_now_unix();
        let one_hour_ago = now - RETENTION_SECS;
        let mut result: HashMap<i32, Vec<CachedKillmail>> = HashMap::new();
        for (system_id, kills) in &data.systems_with_kills {
            if *system_id >= 31_000_000 && *system_id <= 31_999_999 {
                continue;
            }
            let mut filtered = Vec::new();
            for kill in kills {
                if World::has_only_npcs(kill) {
                    continue;
                }
                if let Some(t) = parse_kill_time(&kill.killmail_time) {
                    if t > one_hour_ago {
                        filtered.push(kill.clone());
                    }
                }
            }
            if !filtered.is_empty() {
                filtered.sort_by_key(|k| -parse_kill_time(&k.killmail_time).unwrap_or(0));
                result.insert(*system_id, filtered);
            }
        }
        for (system_id, kills) in &data.highsec_station_kills {
            if *system_id >= 31_000_000 && *system_id <= 31_999_999 {
                continue;
            }
            let mut filtered = Vec::new();
            for kill in kills {
                if World::has_only_npcs(kill) {
                    continue;
                }
                if let Some(t) = parse_kill_time(&kill.killmail_time) {
                    if t > one_hour_ago {
                        let mut k = kill.clone();
                        k.highsec_visible_for = world.faction_short_names_for_kill(&k);
                        filtered.push(k);
                    }
                }
            }
            if !filtered.is_empty() {
                filtered.sort_by_key(|k| -parse_kill_time(&k.killmail_time).unwrap_or(0));
                let entry = result.entry(*system_id).or_default();
                entry.extend(filtered);
                entry.sort_by_key(|k| -parse_kill_time(&k.killmail_time).unwrap_or(0));
            }
        }
        result
    }

    pub fn get_near_trade_hubs_result(&self, _world: &World, route: &RouteFinder) -> Vec<SystemInRange> {
        let data = self.data.read().unwrap();
        let now = crate::util::corpus_now_unix();
        let one_hour_ago = now - RETENTION_SECS;
        let mut result = Vec::new();
        for precalc in data.near_trade_hubs_mode.values() {
            if precalc.system_id >= 31_000_000 && precalc.system_id <= 31_999_999 {
                continue;
            }
            let mut filtered = Vec::new();
            for kill in &precalc.recent_kills {
                if World::has_only_npcs(kill) {
                    continue;
                }
                if let Some(t) = parse_kill_time(&kill.killmail_time) {
                    if t > one_hour_ago {
                        filtered.push(kill.clone());
                    }
                }
            }
            if filtered.is_empty() || precalc.dist > NEAR_TRADE_HUBS_MAX_DISPLAY_JUMPS {
                continue;
            }
            let latest = filtered
                .iter()
                .filter_map(|k| parse_kill_time(&k.killmail_time))
                .max()
                .unwrap_or(0);
            let mut weight = precalc.dist as f64;
            if latest > 0 {
                weight += ((now - latest) as f64) / 60.0;
            }
            let mut inbound = String::new();
            let mut outbound = String::new();
            if !precalc.route.is_empty() {
                let path: Vec<i32> = precalc.route.iter().map(|r| r.system_id).collect();
                let (i, o, _) = route.thera_signature_ids_for_route(&path);
                inbound = i;
                outbound = o;
            }
            result.push(SystemInRange {
                system_id: precalc.system_id,
                name: precalc.name.clone(),
                dist: precalc.dist,
                security: precalc.security,
                recent_kills: filtered,
                via_thera: precalc.via_thera,
                thera_dist: precalc.thera_dist,
                thera_info: precalc.thera_info.clone(),
                thera_inbound_signature: inbound,
                thera_outbound_signature: outbound,
                max_ship_size: precalc.max_ship_size.clone(),
                route: precalc.route.clone(),
                trade_hub: precalc.trade_hub.clone(),
                weight,
                ..Default::default()
            });
        }
        result.sort_by(|a, b| {
            a.weight
                .partial_cmp(&b.weight)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.system_id.cmp(&b.system_id))
                .then_with(|| a.trade_hub.cmp(&b.trade_hub))
        });
        result
    }

    pub fn get_thera_camp_kills(&self, world: &World) -> Vec<CachedKillmail> {
        let data = self.data.read().unwrap();
        let Some(kills) = data.systems_with_kills.get(&THERA_SYSTEM_ID) else {
            return Vec::new();
        };
        let mut out: Vec<CachedKillmail> = kills.iter().filter(|k| is_thera_camp_kill(world, k)).cloned().collect();
        out.sort_by_key(|k| -parse_kill_time(&k.killmail_time).unwrap_or(0));
        out
    }
}

fn is_highsec_classification(world: &World, system_id: i32, is_station: bool) -> bool {
    is_station
        || (!world.is_lawless(system_id)
            && !world.is_lowsec_or_nullsec(system_id)
            && !world.is_pochven(system_id))
}

pub fn is_kill_within_stargate_range(world: &World, kill: &CachedKillmail) -> bool {
    let Some(pos) = kill.victim.position.as_ref() else { return false };
    let (_, _, within, _) = match world.get_kill_position_and_distance(
        kill.solar_system_id,
        kill.zkb.zkb.location_id,
        Some(pos.as_vec3()),
    ) {
        Some(v) => v,
        None => return false,
    };
    within
}

pub fn is_valid_killmail(world: &World, kill: &CachedKillmail) -> (bool, bool) {
    let is_thera = kill.solar_system_id == THERA_SYSTEM_ID;
    if !world.is_lowsec_or_nullsec(kill.solar_system_id)
        && !world.is_pochven(kill.solar_system_id)
        && !is_thera
    {
        if world.is_lawless(kill.solar_system_id) && is_kill_within_stargate_range(world, kill) {
            return (true, false);
        }
        let Some(pos) = kill.victim.position.as_ref() else {
            return (false, false);
        };
        let kill_pos = pos.as_vec3();
        let (dist, _, _) = world.find_nearest_station_distance(kill.solar_system_id, kill_pos);
        if dist > 0.0 && world.killmail_has_opposing_militia(kill) {
            return (true, true);
        }
        if world.killmail_has_opposing_militia(kill) && is_kill_within_stargate_range(world, kill) {
            return (true, false);
        }
        return (false, false);
    }
    if is_thera {
        return (kill.victim.position.is_some(), false);
    }
    let Some(pos) = kill.victim.position.as_ref() else {
        return (false, false);
    };
    if let Some((_, _, within, _)) = world.get_kill_position_and_distance(
        kill.solar_system_id,
        kill.zkb.zkb.location_id,
        Some(pos.as_vec3()),
    ) {
        if within {
            return (true, false);
        }
    }
    (false, false)
}

fn clone_attackers(src: &[ESIAttacker]) -> Vec<ESIAttacker> {
    src.to_vec()
}
fn clone_victim(src: &ESIVictim) -> ESIVictim {
    src.clone()
}

/// Build the fully processed killmail used by precalculated data.
/// Returns (killmail, is_highsec, ok).
pub fn build_cached_killmail(world: &World, killmail: &CachedKillmail) -> Option<(CachedKillmail, bool)> {
    let (valid, is_station) = is_valid_killmail(world, killmail);
    if !valid {
        return None;
    }
    let system = world.get_system(killmail.solar_system_id)?;
    #[allow(unused_assignments)]
    let mut kill_pos = [0.0f64; 3];
    let mut min_distance: Option<f64> = None;
    let mut stargate_info: Option<StargateInfo> = None;
    let mut min_station_dist: Option<f64> = None;
    if killmail.solar_system_id == THERA_SYSTEM_ID {
        let pos = killmail.victim.position.as_ref()?;
        kill_pos = pos.as_vec3();
    } else if is_station {
        let pos = killmail.victim.position.as_ref()?;
        kill_pos = pos.as_vec3();
        let (dist, _, _) = world.find_nearest_station_distance(killmail.solar_system_id, kill_pos);
        if dist > 0.0 {
            min_station_dist = Some(dist);
        }
    } else {
        let pos = killmail.victim.position.as_ref()?;
        let (kp, dist, _, info) = world.get_kill_position_and_distance(
            killmail.solar_system_id,
            killmail.zkb.zkb.location_id,
            Some(pos.as_vec3()),
        )?;
        kill_pos = kp;
        min_distance = Some(dist);
        stargate_info = info;
    }
    let out = CachedKillmail {
        killmail_id: killmail.killmail_id,
        killmail_time: killmail.killmail_time.clone(),
        victim: clone_victim(&killmail.victim),
        attackers: clone_attackers(&killmail.attackers),
        zkb: killmail.zkb.clone(),
        solar_system_id: killmail.solar_system_id,
        kill_location: Some(kill_pos),
        min_distance_to_stargate: min_distance,
        stargate_info,
        min_distance_to_station: min_station_dist,
        highsec_visible_for: String::new(),
    };
    let is_highsec = is_highsec_classification(world, killmail.solar_system_id, is_station);
    let _ = system;
    Some((out, is_highsec))
}

fn apply_killmail_to_data(
    data: &mut PrecalcData,
    world: &World,
    route: &RouteFinder,
    cache: &ProximityCache,
    killmail_id: i32,
    killmail: &CachedKillmail,
) {
    let Some((cached, is_highsec)) = build_cached_killmail(world, killmail) else {
        return;
    };
    let now = crate::util::corpus_now_unix();
    prune_data(data, now - RETENTION_SECS, now);
    data.calculated_killmails.insert(killmail_id, now);
    if is_highsec {
        data.highsec_station_kills
            .entry(killmail.solar_system_id)
            .or_default()
            .push(cached);
        return;
    }
    data.systems_with_kills
        .entry(killmail.solar_system_id)
        .or_default()
        .push(cached);
    precalculate_near_trade_hubs(world, route, cache, data, killmail.solar_system_id);
}

fn prune_data(data: &mut PrecalcData, cutoff: i64, now: i64) {
    if now - data.last_prune_at < PRUNE_INTERVAL_SECS {
        return;
    }
    data.last_prune_at = now;
    fn prune_map(m: &mut HashMap<i32, Vec<CachedKillmail>>, cutoff: i64) {
        m.retain(|_, kills| {
            kills.retain(|k| match parse_kill_time(&k.killmail_time) {
                Some(t) => t >= cutoff,
                None => true,
            });
            !kills.is_empty()
        });
    }
    prune_map(&mut data.systems_with_kills, cutoff);
    prune_map(&mut data.highsec_station_kills, cutoff);
    data.calculated_killmails.retain(|_, t| *t >= cutoff);
}

fn precalculate_near_trade_hubs(
    world: &World,
    route: &RouteFinder,
    cache: &ProximityCache,
    data: &mut PrecalcData,
    target_system_id: i32,
) {
    let Some(target) = world.get_system(target_system_id) else { return };
    let kills = match data.systems_with_kills.get(&target_system_id) {
        Some(k) if !k.is_empty() => k.clone(),
        _ => return,
    };
    struct Candidate {
        name: String,
        distance: i32,
        via_thera: bool,
        thera_info: String,
        max_ship_size: String,
        route: Vec<EveScoutSystem>,
    }
    let mut closest_primary: Option<Candidate> = None;
    let mut special: Vec<Candidate> = Vec::new();
    for hub in &world.trade_hubs {
        if hub.r#type != "primary" && hub.r#type != "special" {
            continue;
        }
        if hub.r#type == "primary" && target_system_id == hub.system_id {
            continue;
        }
        if world.get_system(hub.system_id).is_none() {
            continue;
        }
        let res = get_proximity_route(world, route, cache, hub.system_id, target_system_id);
        if res.dist < 0 {
            continue;
        }
        let cand = Candidate {
            name: hub.name.clone(),
            distance: res.dist,
            via_thera: res.via_thera,
            thera_info: res.thera_info,
            max_ship_size: res.max_ship_size,
            route: res.route,
        };
        if hub.r#type == "primary" {
            if cand.distance > 0 && cand.distance <= NEAR_TRADE_HUBS_MAX_DISPLAY_JUMPS {
                if closest_primary.as_ref().map(|c| cand.distance < c.distance).unwrap_or(true) {
                    closest_primary = Some(cand);
                }
            }
        } else if cand.distance <= NEAR_TRADE_HUBS_MAX_DISPLAY_JUMPS {
            special.push(cand);
        }
    }
    if closest_primary.is_none() && special.is_empty() {
        return;
    }
    let mut sorted_kills = kills;
    sorted_kills.sort_by_key(|k| -parse_kill_time(&k.killmail_time).unwrap_or(0));
    let now = crate::util::corpus_now_unix();
    if let Some(c) = closest_primary {
        let key = format!("{target_system_id}|{}", c.name);
        data.near_trade_hubs_mode.insert(
            key,
            PrecalculatedSystemData {
                system_id: target.system_id,
                name: target.system_name.clone(),
                security: target.security,
                dist: c.distance,
                via_thera: c.via_thera,
                thera_dist: 0,
                thera_info: c.thera_info,
                max_ship_size: c.max_ship_size,
                route: c.route,
                recent_kills: sorted_kills.clone(),
                trade_hub: c.name,
                weight: 0.0,
                last_updated: now,
            },
        );
    }
    for c in special {
        let key = format!("{target_system_id}|{}", c.name);
        data.near_trade_hubs_mode.insert(
            key,
            PrecalculatedSystemData {
                system_id: target.system_id,
                name: target.system_name.clone(),
                security: target.security,
                dist: c.distance,
                via_thera: c.via_thera,
                thera_dist: c.distance,
                thera_info: c.thera_info,
                max_ship_size: c.max_ship_size,
                route: c.route,
                recent_kills: sorted_kills.clone(),
                trade_hub: c.name,
                weight: 0.0,
                last_updated: now,
            },
        );
    }
}

pub fn is_thera_camp_kill(world: &World, kill: &CachedKillmail) -> bool {
    if kill.solar_system_id != THERA_SYSTEM_ID {
        return false;
    }
    if crate::world::THERA_STATION_IDS.contains(&kill.zkb.zkb.location_id) {
        return false;
    }
    let kill_pos = if let Some(p) = &kill.kill_location {
        *p
    } else if let Some(p) = &kill.victim.position {
        p.as_vec3()
    } else {
        return false;
    };
    for station_pos in world.thera_station_positions() {
        if crate::util::distance(kill_pos, station_pos) < crate::world::THERA_CAMP_MIN_DISTANCE_FROM_STATION {
            return false;
        }
    }
    if is_dictor_ship(world, kill.victim.ship_type_id) {
        return true;
    }
    for a in &kill.attackers {
        if is_dictor_ship(world, a.ship_type_id) {
            return true;
        }
        if is_artillery_weapon(world, a.weapon_type_id) {
            return true;
        }
    }
    false
}

fn is_dictor_ship(world: &World, ship_type_id: i32) -> bool {
    matches!(world.type_to_group_id.get(&ship_type_id), Some(541) | Some(894))
}
fn is_artillery_weapon(world: &World, weapon_type_id: i32) -> bool {
    if weapon_type_id == 0 {
        return false;
    }
    world
        .type_to_group_name
        .get(&weapon_type_id)
        .map(|g| g.contains("Artillery"))
        .unwrap_or(false)
}

/// Merge highsec station kills into a near-trade-hub result set (port of mergeHighsecKills).
pub fn merge_highsec_kills(
    result: &mut Vec<SystemInRange>,
    precalc: &Precalc,
    world: &World,
    route: &RouteFinder,
    cache: &ProximityCache,
) {
    let data = precalc.data.read().unwrap();
    let now = crate::util::corpus_now_unix();
    let one_hour_ago = now - RETENTION_SECS;
    let mut index: HashMap<i32, usize> = result.iter().enumerate().map(|(i, s)| (s.system_id, i)).collect();
    for (system_id, kills) in &data.highsec_station_kills {
        if *system_id >= 31_000_000 && *system_id <= 31_999_999 {
            continue;
        }
        let mut filtered: Vec<CachedKillmail> = kills
            .iter()
            .filter(|k| !World::has_only_npcs(k))
            .filter(|k| parse_kill_time(&k.killmail_time).map(|t| t > one_hour_ago).unwrap_or(false))
            .cloned()
            .collect();
        if filtered.is_empty() {
            continue;
        }
        filtered.sort_by_key(|k| -parse_kill_time(&k.killmail_time).unwrap_or(0));
        for k in &mut filtered {
            k.highsec_visible_for = world.faction_short_names_for_kill(k);
        }
        if let Some(&idx) = index.get(system_id) {
            result[idx].highsec_kills.extend(filtered);
            continue;
        }
        let Some(sys) = world.get_system(*system_id) else { continue };
        let mut nearest: Option<(i32, i32, bool, String, String, Vec<EveScoutSystem>, String)> = None;
        for hub in &world.trade_hubs {
            if hub.r#type != "primary" {
                continue;
            }
            let r = get_proximity_route(world, route, cache, hub.system_id, *system_id);
            if r.dist >= 0 && r.dist <= NEAR_TRADE_HUBS_MAX_DISPLAY_JUMPS {
                if nearest.as_ref().map(|n| r.dist < n.0).unwrap_or(true) {
                    nearest = Some((r.dist, hub.system_id, r.via_thera, r.thera_info, r.max_ship_size, r.route, hub.name.clone()));
                }
            }
        }
        let Some((dist, _hub_id, via, info, size, rpath, hub_name)) = nearest else { continue };
        let mut entry = SystemInRange {
            system_id: *system_id,
            name: sys.system_name.clone(),
            security: sys.security,
            dist,
            trade_hub: hub_name,
            highsec_kills: filtered.clone(),
            via_thera: via,
            thera_info: info,
            max_ship_size: size,
            route: rpath,
            ..Default::default()
        };
        if via {
            entry.thera_dist = dist;
        }
        entry.weight = dist as f64;
        if let Some(t) = filtered.iter().filter_map(|k| parse_kill_time(&k.killmail_time)).max() {
            entry.weight += ((now - t) as f64) / 60.0;
        }
        result.push(entry);
        index.insert(*system_id, result.len() - 1);
    }
}

pub fn security_filter_band(display: f64, lawless: bool) -> &'static str {
    if !lawless {
        return crate::util::security_band(display);
    }
    match crate::util::security_band(display) {
        "highsec" => "lowsec",
        _ => "nullsec",
    }
}

pub fn is_lawless_for_filter(world: &World, system_id: i32, display: f64) -> bool {
    world.is_lawless(system_id) && crate::util::security_band(display) != "nullsec"
}

pub fn security_filter_labels(table_html: &str) -> (String, String) {
    let mut nullsec = "Nullsec".to_string();
    let mut lowsec = "Lowsec".to_string();
    if table_html.contains("data-sec='nullsec' data-lawless='true'") {
        nullsec = "Nullsec and lawless lowsec".to_string();
    }
    if table_html.contains("data-sec='lowsec' data-lawless='true'") {
        lowsec = "Lowsec and lawless highsec".to_string();
    }
    (nullsec, lowsec)
}

pub fn display_security_value(s: f64) -> f64 {
    display_security(s)
}
