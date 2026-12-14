use crate::models::System;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const THERA_SYSTEM_ID: i32 = 31000005;
pub const ZARZAKH_SYSTEM_ID: i32 = 30100000;
const THERA_TTL_SECS: i64 = 60;
const THERA_FAILURE_BACKOFF_SECS: i64 = 30;
const EOL_EXPIRY_THRESHOLD_SECS: i64 = 4 * 3600;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct TheraSignatureInfo {
    #[serde(default)]
    pub signature_id: String,
    #[serde(default)]
    pub thera_signature_id: String,
    #[serde(default)]
    pub wh_type: String,
    #[serde(default)]
    pub max_ship_size: String,
    #[serde(default)]
    pub is_eol: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Route {
    pub from_system_id: i32,
    pub to_system_id: i32,
    pub from_system_name: String,
    pub to_system_name: String,
    pub jumps: i32,
    pub path: Vec<i32>,
    pub via_thera: bool,
    pub thera_info: String,
    pub max_ship_size: String,
}

#[derive(Default)]
struct GraphData {
    // System IDs in SDE order, with parallel adjacency/name tables. This keeps BFS
    // allocation-light while preserving Go's neighbor ordering.
    ids: Vec<i32>,
    names: Vec<String>,
    id_to_idx: HashMap<i32, usize>,
    adjacency: Vec<Vec<i32>>,
    thera_signatures: HashMap<i32, TheraSignatureInfo>,
}

impl GraphData {
    fn rebuild_from_systems(&mut self, systems: &[System]) {
        let preserved = std::mem::take(&mut self.thera_signatures);
        self.ids.clear();
        self.names.clear();
        self.id_to_idx.clear();
        self.adjacency.clear();
        self.ids.reserve(systems.len());
        self.names.reserve(systems.len());
        self.adjacency.reserve(systems.len());
        for (idx, sys) in systems.iter().enumerate() {
            self.ids.push(sys.system_id);
            self.names.push(sys.system_name.clone());
            self.id_to_idx.insert(sys.system_id, idx);
            let mut adj: Vec<i32> = Vec::with_capacity(sys.stargates.len());
            for sg in &sys.stargates {
                let dest = sg.destination_stargate_id;
                if !adj.contains(&dest) {
                    adj.push(dest);
                }
            }
            self.adjacency.push(adj);
        }
        self.thera_signatures = preserved;
        self.apply_thera_connections();
    }

    fn apply_thera_connections(&mut self) {
        if self.thera_signatures.is_empty() {
            return;
        }
        let sigs: Vec<(i32, TheraSignatureInfo)> = self
            .thera_signatures
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        for (system_id, info) in sigs {
            if !self.id_to_idx.contains_key(&system_id) {
                continue;
            }
            self.thera_signatures.insert(system_id, info);
            self.add_unique_edge(system_id, THERA_SYSTEM_ID);
            self.add_unique_edge(THERA_SYSTEM_ID, system_id);
        }
    }

    fn add_unique_edge(&mut self, from: i32, to: i32) {
        let Some(&idx) = self.id_to_idx.get(&from) else { return };
        if !self.adjacency[idx].contains(&to) {
            self.adjacency[idx].push(to);
        }
    }

    fn strip_thera_edges(&mut self) {
        let Some(&tidx) = self.id_to_idx.get(&THERA_SYSTEM_ID) else {
            self.thera_signatures.clear();
            return;
        };
        let old = std::mem::take(&mut self.adjacency[tidx]);
        for sys_id in old {
            if let Some(&idx) = self.id_to_idx.get(&sys_id) {
                self.adjacency[idx].retain(|n| *n != THERA_SYSTEM_ID);
            }
        }
    }

    fn name_of(&self, id: i32) -> String {
        self.id_to_idx
            .get(&id)
            .map(|&i| self.names[i].clone())
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default)]
pub struct ShortestPaths {
    pub source: i32,
    pub distances: Vec<i32>,
    pub parents: Vec<i32>,
    pub ids: Vec<i32>,
    pub id_to_idx: HashMap<i32, usize>,
}

impl ShortestPaths {
    pub fn distance(&self, system_id: i32) -> Option<i32> {
        let &idx = self.id_to_idx.get(&system_id)?;
        let d = *self.distances.get(idx)?;
        if d < 0 { None } else { Some(d) }
    }
    pub fn build_path(&self, to_system_id: i32) -> Vec<i32> {
        let Some(&mut_start) = self.id_to_idx.get(&to_system_id) else { return Vec::new() };
        if *self.distances.get(mut_start).unwrap_or(&-1) < 0 {
            return Vec::new();
        }
        let mut rev = Vec::new();
        let mut current = to_system_id;
        loop {
            rev.push(current);
            if current == self.source {
                break;
            }
            let Some(&idx) = self.id_to_idx.get(&current) else { return Vec::new() };
            let parent = *self.parents.get(idx).unwrap_or(&-1);
            if parent == current || parent < 0 {
                return Vec::new();
            }
            current = parent;
        }
        rev.reverse();
        rev
    }
}

type TheraFetchState = Arc<TheraHttpState>;

struct TheraHttpState {
    api_base: RwLock<String>,
    user_agent: RwLock<String>,
    client: reqwest::blocking::Client,
    fetching: AtomicBool,
    last_attempt: AtomicI64,
    last_fetch: AtomicI64,
}

pub struct RouteFinder {
    graph: Arc<RwLock<GraphData>>,
    thera: TheraFetchState,
}

impl RouteFinder {
    pub fn new(systems: &[System], user_agent: &str) -> Arc<Self> {
        let mut graph = GraphData::default();
        graph.rebuild_from_systems(systems);
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(if user_agent.is_empty() { "EvePvPRadar-Rust" } else { user_agent })
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Arc::new(Self {
            graph: Arc::new(RwLock::new(graph)),
            thera: Arc::new(TheraHttpState {
                api_base: RwLock::new("https://api.eve-scout.com".to_string()),
                user_agent: RwLock::new(user_agent.to_string()),
                client,
                fetching: AtomicBool::new(false),
                last_attempt: AtomicI64::new(0),
                last_fetch: AtomicI64::new(0),
            }),
        })
    }

    pub fn set_user_agent(&self, ua: &str) {
        *self.thera.user_agent.write().unwrap() = ua.to_string();
    }

    pub fn set_thera_api_base(&self, base: &str) {
        *self.thera.api_base.write().unwrap() = base.to_string();
    }

    pub fn rebuild_graph(&self, systems: &[System]) {
        let mut g = self.graph.write().unwrap();
        g.rebuild_from_systems(systems);
    }

    pub fn system_count(&self) -> usize {
        self.graph.read().unwrap().ids.len()
    }

    pub fn system_name(&self, id: i32) -> String {
        self.graph.read().unwrap().name_of(id)
    }

    pub fn find_shortest_route(&self, from: i32, to: i32, max_jumps: i32) -> Option<Route> {
        let g = self.graph.read().unwrap();
        let Some(&from_idx) = g.id_to_idx.get(&from) else { return None };
        let Some(&to_idx) = g.id_to_idx.get(&to) else { return None };
        if from == to {
            return Some(Route {
                from_system_id: from,
                to_system_id: to,
                from_system_name: g.names[from_idx].clone(),
                to_system_name: g.names[to_idx].clone(),
                jumps: 0,
                path: vec![from],
                ..Default::default()
            });
        }
        let n = g.ids.len();
        let mut parent = vec![-1i32; n];
        let mut dist = vec![-1i32; n];
        let mut queue = std::collections::VecDeque::with_capacity(1024);
        dist[from_idx] = 0;
        parent[from_idx] = from;
        queue.push_back(from_idx);
        while let Some(cur) = queue.pop_front() {
            let d = dist[cur];
            if max_jumps > 0 && d >= max_jumps {
                continue;
            }
            for &nb in &g.adjacency[cur] {
                if nb == ZARZAKH_SYSTEM_ID {
                    continue;
                }
                let Some(&nidx) = g.id_to_idx.get(&nb) else { continue };
                if dist[nidx] >= 0 {
                    continue;
                }
                if nb == to {
                    dist[nidx] = d + 1;
                    parent[nidx] = g.ids[cur];
                    let mut path = vec![to];
                    let mut c = g.ids[cur];
                    loop {
                        path.push(c);
                        if c == from {
                            break;
                        }
                        let Some(&cidx) = g.id_to_idx.get(&c) else { break };
                        c = parent[cidx];
                    }
                    path.reverse();
                    return Some(Route {
                        from_system_id: from,
                        to_system_id: to,
                        from_system_name: g.names[from_idx].clone(),
                        to_system_name: g.names[to_idx].clone(),
                        jumps: path.len() as i32 - 1,
                        path,
                        ..Default::default()
                    });
                }
                dist[nidx] = d + 1;
                parent[nidx] = g.ids[cur];
                queue.push_back(nidx);
            }
        }
        None
    }

    pub fn find_shortest_paths_from(&self, from: i32, max_jumps: i32) -> ShortestPaths {
        let g = self.graph.read().unwrap();
        let n = g.ids.len();
        let mut distances = vec![-1i32; n];
        let mut parents = vec![i32::MIN; n];
        let Some(&from_idx) = g.id_to_idx.get(&from) else {
            return ShortestPaths { source: from, distances, parents, ids: g.ids.clone(), id_to_idx: g.id_to_idx.clone() };
        };
        distances[from_idx] = 0;
        parents[from_idx] = from;
        let mut queue = std::collections::VecDeque::with_capacity(1024);
        queue.push_back(from_idx);
        while let Some(cur) = queue.pop_front() {
            let d = distances[cur];
            if max_jumps > 0 && d >= max_jumps {
                continue;
            }
            for &nb in &g.adjacency[cur] {
                if nb == ZARZAKH_SYSTEM_ID {
                    continue;
                }
                let Some(&nidx) = g.id_to_idx.get(&nb) else { continue };
                if distances[nidx] >= 0 {
                    continue;
                }
                distances[nidx] = d + 1;
                parents[nidx] = g.ids[cur];
                queue.push_back(nidx);
            }
        }
        ShortestPaths {
            source: from,
            distances,
            parents,
            ids: g.ids.clone(),
            id_to_idx: g.id_to_idx.clone(),
        }
    }

    pub fn find_shortest_route_with_thera(&self, from: i32, to: i32, max_jumps: i32) -> Option<Route> {
        self.trigger_thera_refresh();
        let direct = self.find_shortest_route(from, to, max_jumps);
        let mut thera_route: Option<Route> = None;
        if let Some(to_thera) = self.find_shortest_route(from, THERA_SYSTEM_ID, max_jumps) {
            if let Some(from_thera) = self.find_shortest_route(THERA_SYSTEM_ID, to, max_jumps) {
                let mut combined = to_thera.path.clone();
                combined.extend_from_slice(&from_thera.path[1..]);
                let (max_ship_size, _eol) = {
                    let g = self.graph.read().unwrap();
                    let mut after = String::new();
                    let mut before = String::new();
                    for i in 1..combined.len() {
                        if combined[i - 1] == THERA_SYSTEM_ID {
                            if let Some(sig) = g.thera_signatures.get(&combined[i]) {
                                after = if sig.max_ship_size.is_empty() { "Capital".into() } else { sig.max_ship_size.clone() };
                            }
                            break;
                        }
                    }
                    for i in 0..combined.len().saturating_sub(1) {
                        if combined[i + 1] == THERA_SYSTEM_ID {
                            if let Some(sig) = g.thera_signatures.get(&combined[i]) {
                                before = if sig.max_ship_size.is_empty() { "Capital".into() } else { sig.max_ship_size.clone() };
                            }
                            break;
                        }
                    }
                    (more_restrictive(&before, &after), false)
                };
                let jumps = combined.len() as i32 - 1;
                if max_jumps <= 0 || jumps <= max_jumps {
                    thera_route = Some(Route {
                        from_system_id: from,
                        to_system_id: to,
                        from_system_name: self.system_name(from),
                        to_system_name: self.system_name(to),
                        jumps,
                        path: combined,
                        via_thera: true,
                        thera_info: "Route via Thera".into(),
                        max_ship_size: if max_ship_size.is_empty() { "Capital".into() } else { max_ship_size },
                    });
                }
            }
        }
        match (direct, thera_route) {
            (None, Some(t)) => Some(t),
            (Some(d), None) => Some(d),
            (Some(d), Some(t)) => {
                if d.jumps <= t.jumps { Some(d) } else { Some(t) }
            }
            (None, None) => None,
        }
    }

    pub fn thera_signatures_count(&self) -> usize {
        self.graph.read().unwrap().thera_signatures.len()
    }

    pub fn thera_fingerprint(&self) -> String {
        let g = self.graph.read().unwrap();
        if g.thera_signatures.is_empty() {
            return String::new();
        }
        let mut ids: Vec<i32> = g.thera_signatures.keys().copied().collect();
        ids.sort_unstable();
        let mut s = String::new();
        for (i, id) in ids.iter().enumerate() {
            if i > 0 {
                s.push('|');
            }
            if let Some(info) = g.thera_signatures.get(id) {
                s.push_str(&format!("{id}:{}", info.signature_id));
            }
        }
        s
    }

    pub fn thera_info_for_route(&self, path: &[i32]) -> (String, bool) {
        let g = self.graph.read().unwrap();
        let mut after = String::new();
        let mut before = String::new();
        let mut eol = false;
        for i in 1..path.len() {
            if path[i - 1] == THERA_SYSTEM_ID {
                if let Some(sig) = g.thera_signatures.get(&path[i]) {
                    after = if sig.max_ship_size.is_empty() { "Capital".into() } else { sig.max_ship_size.clone() };
                    eol |= sig.is_eol;
                }
                break;
            }
        }
        for i in 0..path.len().saturating_sub(1) {
            if path[i + 1] == THERA_SYSTEM_ID {
                if let Some(sig) = g.thera_signatures.get(&path[i]) {
                    before = if sig.max_ship_size.is_empty() { "Capital".into() } else { sig.max_ship_size.clone() };
                    eol |= sig.is_eol;
                }
                break;
            }
        }
        let size = more_restrictive(&before, &after);
        (size, eol)
    }

    pub fn thera_signature_ids_for_route(&self, path: &[i32]) -> (String, String, bool) {
        let g = self.graph.read().unwrap();
        let mut inbound = String::new();
        let mut outbound = String::new();
        let mut eol = false;
        for i in 1..path.len() {
            if path[i - 1] == THERA_SYSTEM_ID {
                if let Some(sig) = g.thera_signatures.get(&path[i]) {
                    outbound = if sig.thera_signature_id.is_empty() {
                        sig.signature_id.clone()
                    } else {
                        sig.thera_signature_id.clone()
                    };
                    eol |= sig.is_eol;
                }
                break;
            }
        }
        for i in 0..path.len().saturating_sub(1) {
            if path[i + 1] == THERA_SYSTEM_ID {
                if let Some(sig) = g.thera_signatures.get(&path[i]) {
                    inbound = sig.signature_id.clone();
                    eol |= sig.is_eol;
                }
                break;
            }
        }
        (inbound, outbound, eol)
    }

    pub fn set_mock_thera_signatures(&self, signatures: &HashMap<i32, String>, wh_types: &HashMap<i32, String>, eol: &HashMap<i32, bool>) {
        let mut g = self.graph.write().unwrap();
        g.strip_thera_edges();
        g.thera_signatures.clear();
        for (system_id, sig_name) in signatures {
            let info = TheraSignatureInfo {
                signature_id: sig_name.clone(),
                thera_signature_id: sig_name.clone(),
                wh_type: wh_types.get(system_id).cloned().unwrap_or_default(),
                max_ship_size: "Capital".to_string(),
                is_eol: eol.get(system_id).copied().unwrap_or(false),
            };
            g.thera_signatures.insert(*system_id, info);
            g.add_unique_edge(*system_id, THERA_SYSTEM_ID);
            g.add_unique_edge(THERA_SYSTEM_ID, *system_id);
        }
    }

    pub fn ensure_thera_signatures_fresh(&self) {
        self.trigger_thera_refresh();
    }

    fn trigger_thera_refresh(&self) {
        if std::env::var("KILL_CORPUS").map(|v| !v.is_empty()).unwrap_or(false) {
            return;
        }
        if !self.thera_refresh_needed() {
            return;
        }
        self.spawn_thera_fetch();
    }

    /// Force a Thera signature refresh, bypassing the TTL/backoff check.
    pub fn force_fetch_thera_signatures(&self) {
        if std::env::var("KILL_CORPUS").map(|v| !v.is_empty()).unwrap_or(false) {
            return;
        }
        self.spawn_thera_fetch();
    }

    fn spawn_thera_fetch(&self) {
        if self
            .thera
            .fetching
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        self.thera.last_attempt.store(now_secs(), Ordering::Release);
        let graph = self.graph.clone();
        let thera = self.thera.clone();
        std::thread::spawn(move || {
            let result = fetch_thera_signatures(&thera);
            if let Some(sigs) = result {
                let mut g = graph.write().unwrap();
                g.strip_thera_edges();
                g.thera_signatures.clear();
                let entries: Vec<(i32, TheraSignatureInfo)> = sigs.into_iter().collect();
                for (sys, info) in entries {
                    g.thera_signatures.insert(sys, info);
                    g.add_unique_edge(sys, THERA_SYSTEM_ID);
                    g.add_unique_edge(THERA_SYSTEM_ID, sys);
                }
                thera.last_fetch.store(now_secs(), Ordering::Release);
            }
            thera.fetching.store(false, Ordering::Release);
        });
    }

    fn thera_refresh_needed(&self) -> bool {
        let now = now_secs();
        let attempt = self.thera.last_attempt.load(Ordering::Acquire);
        if attempt != 0 && now - attempt < THERA_FAILURE_BACKOFF_SECS {
            return false;
        }
        let fetched = self.thera.last_fetch.load(Ordering::Acquire);
        if fetched != 0 && now - fetched < THERA_TTL_SECS {
            return false;
        }
        true
    }
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn more_restrictive(a: &str, b: &str) -> String {
    fn rank(s: &str) -> i32 {
        match s {
            "Destroyer" => 1,
            "Battlecruiser" => 2,
            "Battleship" => 3,
            "Freighter" => 4,
            "Capital" => 5,
            _ => 5,
        }
    }
    if a.is_empty() { return b.to_string(); }
    if b.is_empty() { return a.to_string(); }
    if rank(a) <= rank(b) { a.to_string() } else { b.to_string() }
}

pub fn convert_max_ship_size_enum(v: &str) -> String {
    match v.trim().to_lowercase().as_str() {
        "small" => "Destroyer",
        "medium" => "Battlecruiser",
        "large" => "Battleship",
        "xlarge" => "Freighter",
        "capital" => "Capital",
        "unknown" => "Capital",
        _ => "Capital",
    }
    .to_string()
}

fn fetch_thera_signatures(state: &TheraHttpState) -> Option<HashMap<i32, TheraSignatureInfo>> {
    let base = state.api_base.read().unwrap().clone();
    let ua = state.user_agent.read().unwrap().clone();
    let url = format!("{}/v2/public/signatures", base);
    let resp = state
        .client
        .get(&url)
        .header("User-Agent", &ua)
        .header("X-User-Agent", &ua)
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.text().ok()?;
    let raw: Vec<Value> = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(_) => {
            #[derive(Deserialize)]
            struct Wrap {
                #[serde(default)]
                signatures: Vec<Value>,
            }
            serde_json::from_str::<Wrap>(&body).ok()?.signatures
        }
    };
    let mut out: HashMap<i32, TheraSignatureInfo> = HashMap::new();
    for sig in raw {
        let get_i = |k: &str| -> i32 {
            match sig.get(k) {
                Some(Value::Number(n)) => n.as_i64().unwrap_or(0) as i32,
                Some(Value::String(s)) => s.parse().unwrap_or(0),
                _ => 0,
            }
        };
        let get_s = |k: &str| -> String {
            match sig.get(k) {
                Some(Value::String(s)) => s.trim().to_string(),
                Some(v) if !v.is_null() => v.to_string(),
                _ => String::new(),
            }
        };
        let mut in_system = get_i("in_system_id");
        if in_system == 0 {
            in_system = get_i("system_id");
        }
        let mut out_system = get_i("out_system_id");
        if out_system == 0 {
            out_system = get_i("leads_to_system_id");
        }
        let in_name = get_s("in_system_name");
        let out_name = get_s("out_system_name");
        let is_thera = out_system == THERA_SYSTEM_ID
            || in_system == THERA_SYSTEM_ID
            || out_name == "Thera"
            || in_name == "Thera";
        if !is_thera || (in_system <= 0 && out_system <= 0) {
            continue;
        }
        let mut kspace_sig = get_s("in_signature");
        let mut thera_sig = get_s("out_signature");
        if in_system == THERA_SYSTEM_ID {
            std::mem::swap(&mut kspace_sig, &mut thera_sig);
        }
        if kspace_sig.is_empty() {
            kspace_sig = get_s("signature_id");
        }
        if kspace_sig.is_empty() {
            kspace_sig = get_s("id");
        }
        let connecting = if out_system == THERA_SYSTEM_ID {
            in_system
        } else if in_system == THERA_SYSTEM_ID {
            out_system
        } else {
            continue;
        };
        if connecting == 0 {
            continue;
        }
        let mut raw_size = get_s("max_ship_size");
        if raw_size.is_empty() {
            raw_size = get_s("maxShipSize");
        }
        let max_ship_size = if raw_size.is_empty() {
            "Capital".to_string()
        } else {
            convert_max_ship_size_enum(&raw_size)
        };
        let eol = sig.get("eol").and_then(|v| v.as_bool()).unwrap_or(false)
            || sig.get("wh_eol").and_then(|v| v.as_bool()).unwrap_or(false)
            || is_eol_from_expires_at(&get_s("expires_at"));
        let info = TheraSignatureInfo {
            signature_id: kspace_sig,
            thera_signature_id: thera_sig,
            wh_type: get_s("wh_type"),
            max_ship_size,
            is_eol: eol,
        };
        if let Some(existing) = out.get_mut(&connecting) {
            if existing.signature_id.is_empty() {
                existing.signature_id = info.signature_id.clone();
            }
            if existing.thera_signature_id.is_empty() {
                existing.thera_signature_id = info.thera_signature_id.clone();
            }
            if !info.wh_type.is_empty() {
                existing.wh_type = info.wh_type.clone();
            }
            if existing.max_ship_size.is_empty() || existing.max_ship_size == "Capital" {
                existing.max_ship_size = info.max_ship_size.clone();
            }
            existing.is_eol |= info.is_eol;
        } else {
            out.insert(connecting, info);
        }
    }
    Some(out)
}

fn is_eol_from_expires_at(s: &str) -> bool {
    let s = s.trim();
    if s.len() < 19 {
        return false;
    }
    let unix = crate::util::parse_kill_time(&s[..19]);
    match unix {
        Some(t) => {
            let remain = t - now_secs();
            remain > 0 && remain < EOL_EXPIRY_THRESHOLD_SECS
        }
        None => false,
    }
}
