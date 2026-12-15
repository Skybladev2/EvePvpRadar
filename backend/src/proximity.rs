use crate::models::EveScoutSystem;
use crate::route::{RouteFinder, THERA_SYSTEM_ID};
use crate::world::World;
use std::collections::HashMap;
use std::sync::Mutex;

pub const MAX_RANGE_JUMPS: i32 = 15;
const CACHE_MAX_SIZE: usize = 10_000;

#[derive(Clone, Debug)]
pub struct RouteResult {
    pub via_thera: bool,
    pub dist: i32,
    pub thera_info: String,
    pub thera_inbound_sig: String,
    pub thera_outbound_sig: String,
    pub max_ship_size: String,
    pub route: Vec<EveScoutSystem>,
}

impl Default for RouteResult {
    fn default() -> Self {
        Self {
            via_thera: false,
            dist: -1,
            thera_info: String::new(),
            thera_inbound_sig: String::new(),
            thera_outbound_sig: String::new(),
            max_ship_size: String::new(),
            route: Vec::new(),
        }
    }
}

struct PcInner {
    entries: HashMap<(i32, i32), RouteResult>,
    order: Vec<(i32, i32)>, // front = most recently used
    fp: String,
}

pub struct ProximityCache {
    inner: Mutex<PcInner>,
}

impl ProximityCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(PcInner { entries: HashMap::new(), order: Vec::new(), fp: String::new() }),
        }
    }

    fn get(&self, key: (i32, i32)) -> Option<RouteResult> {
        let mut inner = self.inner.lock().unwrap();
        let ent = inner.entries.get(&key).cloned()?;
        if let Some(pos) = inner.order.iter().position(|k| *k == key) {
            let k = inner.order.remove(pos);
            inner.order.insert(0, k);
        }
        Some(ent)
    }

    fn set(&self, key: (i32, i32), ent: RouteResult) {
        let mut inner = self.inner.lock().unwrap();
        if inner.entries.contains_key(&key) {
            if let Some(pos) = inner.order.iter().position(|k| *k == key) {
                inner.order.remove(pos);
            }
        }
        inner.order.insert(0, key);
        inner.entries.insert(key, ent);
        while inner.entries.len() > CACHE_MAX_SIZE {
            if let Some(last) = inner.order.pop() {
                inner.entries.remove(&last);
            } else {
                break;
            }
        }
    }

    fn sync_fingerprint(&self, fp: String) {
        let mut inner = self.inner.lock().unwrap();
        if inner.fp.is_empty() {
            inner.fp = fp;
            return;
        }
        if inner.fp == fp {
            return;
        }
        inner.entries.clear();
        inner.order.clear();
        inner.fp = fp;
    }

    pub fn entries(&self) -> usize {
        self.inner.lock().unwrap().entries.len()
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.entries.clear();
        inner.order.clear();
        inner.fp.clear();
    }
}

pub fn refresh_thera_and_get_fingerprint(route: &RouteFinder) -> String {
    route.ensure_thera_signatures_fresh();
    format!("{}|layout:0", route.thera_fingerprint())
}

fn build_eve_scout_route(world: &World, path: &[i32]) -> Vec<EveScoutSystem> {
    let mut out = Vec::with_capacity(path.len());
    for id in path {
        if let Some(s) = world.get_system(*id) {
            out.push(EveScoutSystem {
                system_id: s.system_id,
                system_name: s.system_name.clone(),
                security_status: s.security,
                ..Default::default()
            });
        }
    }
    out
}

pub fn check_route_via_thera(world: &World, route: &RouteFinder, from: i32, to: i32, max_jumps: i32) -> RouteResult {
    let Some(r) = route.find_shortest_route_with_thera(from, to, max_jumps) else {
        return RouteResult::default();
    };
    let mut via_thera = r.via_thera;
    let mut contains_thera = false;
    for id in &r.path {
        if *id == THERA_SYSTEM_ID {
            via_thera = true;
            contains_thera = true;
            break;
        }
    }
    let mut thera_info = String::new();
    let mut inbound = String::new();
    let mut outbound = String::new();
    let mut max_ship = String::new();
    if via_thera {
        thera_info = "Thera".to_string();
        max_ship = r.max_ship_size.clone();
        if contains_thera {
            let (lookup, is_eol) = route.thera_info_for_route(&r.path);
            if max_ship.is_empty() && !lookup.is_empty() {
                max_ship = lookup;
            }
            let (i, o, _) = route.thera_signature_ids_for_route(&r.path);
            inbound = i;
            outbound = o;
            if is_eol && !thera_info.contains("EOL") {
                thera_info.push_str(" (EOL)");
            }
        }
    }
    RouteResult {
        via_thera,
        dist: r.jumps,
        thera_info,
        thera_inbound_sig: inbound,
        thera_outbound_sig: outbound,
        max_ship_size: max_ship,
        route: build_eve_scout_route(world, &r.path),
    }
}

pub fn get_proximity_route(
    world: &World,
    route: &RouteFinder,
    cache: &ProximityCache,
    from: i32,
    to: i32,
) -> RouteResult {
    let fp = refresh_thera_and_get_fingerprint(route);
    cache.sync_fingerprint(fp);
    if let Some(e) = cache.get((from, to)) {
        return e;
    }
    let res = check_route_via_thera(world, route, from, to, MAX_RANGE_JUMPS);
    cache.set((from, to), res.clone());
    res
}

pub fn get_proximity_routes_batch(
    world: &World,
    route: &RouteFinder,
    cache: &ProximityCache,
    from: i32,
    targets: &[i32],
    max_jumps: i32,
) -> HashMap<i32, RouteResult> {
    let mut results: HashMap<i32, RouteResult> = HashMap::with_capacity(targets.len());
    let fp = refresh_thera_and_get_fingerprint(route);
    cache.sync_fingerprint(fp);
    let mut remaining = Vec::new();
    for t in targets {
        if let Some(e) = cache.get((from, *t)) {
            results.insert(*t, e);
        } else {
            remaining.push(*t);
        }
    }
    if remaining.is_empty() {
        return results;
    }
    let from_paths = route.find_shortest_paths_from(from, max_jumps);
    let thera_paths = route.find_shortest_paths_from(THERA_SYSTEM_ID, max_jumps);
    let from_to_thera = from_paths.distance(THERA_SYSTEM_ID);
    let path_to_thera = from_to_thera.map(|_| from_paths.build_path(THERA_SYSTEM_ID)).unwrap_or_default();
    for t in remaining {
        let mut best_via_thera = false;
        let mut best_dist = -1;
        let mut best_path: Vec<i32> = Vec::new();
        if let Some(d) = from_paths.distance(t) {
            best_dist = d;
            best_path = from_paths.build_path(t);
        }
        if let Some(d0) = from_to_thera {
            if let Some(d1) = thera_paths.distance(t) {
                let via_dist = d0 + d1;
                if best_dist < 0 || via_dist < best_dist {
                    let path_from_thera = thera_paths.build_path(t);
                    if !path_to_thera.is_empty() && !path_from_thera.is_empty() {
                        let mut combined = path_to_thera.clone();
                        combined.extend_from_slice(&path_from_thera[1..]);
                        best_path = combined;
                        best_dist = via_dist;
                        best_via_thera = true;
                    }
                }
            }
        }
        if best_dist < 0 || best_path.is_empty() {
            results.insert(t, RouteResult::default());
            continue;
        }
        let mut result = RouteResult {
            via_thera: best_via_thera,
            dist: best_dist,
            route: build_eve_scout_route(world, &best_path),
            ..Default::default()
        };
        let contains_thera = best_path.contains(&THERA_SYSTEM_ID);
        if best_via_thera || contains_thera {
            if contains_thera && !best_via_thera {
                result.via_thera = true;
            }
            result.thera_info = "Thera".to_string();
            let (size, is_eol) = route.thera_info_for_route(&best_path);
            if !size.is_empty() {
                result.max_ship_size = size;
            }
            let (i, o, _) = route.thera_signature_ids_for_route(&best_path);
            result.thera_inbound_sig = i;
            result.thera_outbound_sig = o;
            if is_eol {
                result.thera_info.push_str(" (EOL)");
            }
        }
        results.insert(t, result.clone());
        cache.set((from, t), result);
    }
    results
}
