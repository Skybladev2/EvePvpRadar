use crate::config::Config;
use crate::models::{ItemGroup, ItemType, Stargate, StationSde, System};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

const SDE_API_BASE: &str = "https://sde.evetech.net/tranquility/latest/";
const REQUIRED_TABLES: [&str; 5] = ["mapSolarSystems", "mapStargates", "npcStations", "groups", "types"];

#[derive(Debug, Deserialize)]
struct SdeJsonlInfo {
    #[serde(default)]
    url: String,
}
#[derive(Debug, Deserialize)]
struct SdeTableIndex {
    #[serde(default)]
    version: String,
    #[serde(default)]
    jsonl: Option<SdeJsonlInfo>,
}
#[derive(Debug, Deserialize)]
struct SdeIndex {
    #[serde(default)]
    release: String,
    #[serde(default)]
    build_number: i64,
    #[serde(default)]
    tables: HashMap<String, SdeTableIndex>,
}
#[derive(Debug, Default, serde::Serialize, Deserialize)]
struct SdeManifest {
    #[serde(default)]
    release: String,
    #[serde(default)]
    build_number: i64,
    #[serde(default)]
    tables: HashMap<String, String>,
}

fn table_file(cfg: &Config, names: &[&str]) -> Option<PathBuf> {
    for name in names {
        let direct = cfg.sde_dir.join(format!("{name}.jsonl"));
        if direct.is_file() && fs::metadata(&direct).map(|m| m.len() > 0).unwrap_or(false) {
            return Some(direct);
        }
    }
    // Nested legacy layouts: bounded recursive search for the first matching filename.
    fn walk(dir: &Path, wanted: &[String], depth: usize, found: &mut Option<PathBuf>) {
        if depth > 6 || found.is_some() {
            return;
        }
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, wanted, depth + 1, found);
                if found.is_some() {
                    return;
                }
            } else if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                if wanted.iter().any(|w| w == name) {
                    *found = Some(p);
                    return;
                }
            }
        }
    }
    let wanted: Vec<String> = names.iter().map(|n| format!("{n}.jsonl")).collect();
    let mut found = None;
    walk(&cfg.sde_dir, &wanted, 0, &mut found);
    found
}

pub fn read_json_lines<F: FnMut(&str)>(path: &Path, mut handle: F) -> std::io::Result<()> {
    let f = File::open(path)?;
    let mut reader = BufReader::with_capacity(256 * 1024, f);
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        if line.is_empty() {
            continue;
        }
        if let Ok(s) = std::str::from_utf8(&line) {
            handle(s);
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct SolarSystemSde {
    #[serde(rename = "solarSystemID", default)]
    solar_system_id: i32,
    #[serde(rename = "regionID", default)]
    region_id: i32,
    #[serde(rename = "securityStatus")]
    security_status: Option<f64>,
    #[serde(default)]
    name: HashMap<String, String>,
}

#[derive(Deserialize)]
struct PosSde {
    #[serde(default)]
    x: f64,
    #[serde(default)]
    y: f64,
    #[serde(default)]
    z: f64,
}
#[derive(Deserialize)]
struct DestinationSde {
    #[serde(rename = "solarSystemID", default)]
    solar_system_id: i32,
}
#[derive(Deserialize)]
struct StargateSde {
    #[serde(rename = "stargateID", default)]
    stargate_id: i32,
    #[serde(rename = "solarSystemID", default)]
    solar_system_id: i32,
    #[serde(default)]
    position: Option<PosSde>,
    #[serde(default)]
    destination: Option<DestinationSde>,
}

pub fn load_systems_from_sde(cfg: &Config) -> Result<Vec<System>, String> {
    let systems_file = table_file(cfg, &["mapSolarSystems"]).ok_or("SDE table mapSolarSystems.jsonl not found")?;
    let mut systems: Vec<System> = Vec::with_capacity(9000);
    read_json_lines(&systems_file, |line| {
        let Ok(rec) = serde_json::from_str::<SolarSystemSde>(line) else { return };
        let Some(sec) = rec.security_status else { return };
        let Some(name) = rec.name.get("en").filter(|s| !s.trim().is_empty()) else { return };
        if rec.solar_system_id == 0 {
            return;
        }
        systems.push(System {
            system_id: rec.solar_system_id,
            system_name: name.clone(),
            stargates: Vec::new(),
            security: sec,
            region_id: rec.region_id,
        });
    })
    .map_err(|e| format!("failed to read systems file: {e}"))?;

    let gates_file = table_file(cfg, &["mapStargates"]).ok_or("SDE table mapStargates.jsonl not found")?;
    let mut by_system: HashMap<i32, Vec<Stargate>> = HashMap::with_capacity(9000);
    read_json_lines(&gates_file, |line| {
        let Ok(rec) = serde_json::from_str::<StargateSde>(line) else { return };
        let dest = rec.destination.map(|d| d.solar_system_id).unwrap_or(0);
        if rec.stargate_id == 0 || rec.solar_system_id == 0 || dest == 0 {
            return;
        }
        let p = rec.position.unwrap_or(PosSde { x: 0.0, y: 0.0, z: 0.0 });
        by_system.entry(rec.solar_system_id).or_default().push(Stargate {
            id: rec.stargate_id,
            position: [p.x, p.y, p.z],
            destination_stargate_id: dest,
        });
    })
    .map_err(|e| format!("failed to read stargates file: {e}"))?;

    for s in &mut systems {
        s.stargates = by_system.remove(&s.system_id).unwrap_or_default();
    }
    Ok(systems)
}

pub fn load_generated_systems(cfg: &Config) -> Option<Vec<System>> {
    let p = cfg.generated_dir.join("systems.json");
    let data = fs::read_to_string(p).ok()?;
    let systems: Vec<System> = serde_json::from_str(&data).ok()?;
    if systems.is_empty() { None } else { Some(systems) }
}

pub fn load_groups(cfg: &Config) -> HashMap<String, String> {
    if let Ok(data) = fs::read_to_string(cfg.generated_dir.join("groups.json")) {
        if let Ok(m) = serde_json::from_str::<HashMap<String, String>>(&data) {
            if !m.is_empty() {
                return m;
            }
        }
    }
    let Some(path) = table_file(cfg, &["groups"]) else { return HashMap::new() };
    let mut out = HashMap::new();
    let _ = read_json_lines(&path, |line| {
        if let Ok(g) = serde_json::from_str::<ItemGroup>(line) {
            if let Some(en) = g.name.get("en") {
                out.insert(g.group_id.to_string(), en.clone());
            }
        }
    });
    out
}

pub fn load_group_categories(cfg: &Config) -> HashMap<i32, i32> {
    let Some(path) = table_file(cfg, &["groups"]) else { return HashMap::new() };
    let mut out = HashMap::new();
    let _ = read_json_lines(&path, |line| {
        if let Ok(g) = serde_json::from_str::<ItemGroup>(line) {
            out.insert(g.group_id, g.category_id);
        }
    });
    out
}

pub fn load_types(cfg: &Config) -> HashMap<i32, String> {
    let cached = cfg.generated_dir.join("types_desc.json");
    if let Ok(data) = fs::read_to_string(&cached) {
        if let Ok(m) = serde_json::from_str::<HashMap<i32, String>>(&data) {
            if !m.is_empty() {
                return m;
            }
        }
    }
    let Some(path) = table_file(cfg, &["types"]) else { return HashMap::new() };
    let mut out = HashMap::new();
    let _ = read_json_lines(&path, |line| {
        let Ok(t) = serde_json::from_str::<ItemType>(line) else { return };
        let has_desc = t.description.get("en").map(|d| !d.trim().is_empty()).unwrap_or(false);
        if !has_desc {
            return;
        }
        if let Some(name) = t.name.get("en").filter(|n| !n.trim().is_empty()) {
            out.insert(t.type_id, name.clone());
        }
    });
    out
}

pub fn load_type_to_group(cfg: &Config) -> HashMap<i32, i32> {
    let cached = cfg.generated_dir.join("typeToGroup.json");
    if let Ok(data) = fs::read_to_string(&cached) {
        if let Ok(m) = serde_json::from_str::<HashMap<String, i32>>(&data) {
            let out: HashMap<i32, i32> = m
                .into_iter()
                .filter_map(|(k, v)| k.parse::<i32>().ok().map(|id| (id, v)))
                .collect();
            if !out.is_empty() {
                return out;
            }
        }
    }
    let Some(path) = table_file(cfg, &["types"]) else { return HashMap::new() };
    let mut out = HashMap::new();
    let _ = read_json_lines(&path, |line| {
        if let Ok(t) = serde_json::from_str::<ItemType>(line) {
            out.insert(t.type_id, t.group_id);
        }
    });
    out
}

#[derive(Deserialize)]
struct StationSdeRec {
    #[serde(rename = "stationID", default)]
    station_id: i32,
    #[serde(rename = "stationName", default)]
    station_name: String,
    #[serde(rename = "solarSystemID", default)]
    solar_system_id: i32,
    #[serde(default)]
    position: Option<PosSde>,
}

pub fn load_stations(cfg: &Config) -> Vec<StationSde> {
    let Some(path) = table_file(cfg, &["npcStations", "staStations"]) else { return Vec::new() };
    let mut out = Vec::with_capacity(20000);
    let _ = read_json_lines(&path, |line| {
        let Ok(s) = serde_json::from_str::<StationSdeRec>(line) else { return };
        if s.station_id == 0 || s.solar_system_id == 0 {
            return;
        }
        let name = if s.station_name.is_empty() {
            format!("Station {}", s.station_id)
        } else {
            s.station_name
        };
        let p = s.position.unwrap_or(PosSde { x: 0.0, y: 0.0, z: 0.0 });
        out.push(StationSde {
            station_id: s.station_id,
            name,
            system_id: s.solar_system_id,
            position: [p.x, p.y, p.z],
        });
    });
    out
}

fn manifest_path(cfg: &Config) -> PathBuf {
    cfg.sde_dir.join(".manifest.json")
}

fn read_manifest(cfg: &Config) -> SdeManifest {
    fs::read_to_string(manifest_path(cfg))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn write_manifest(cfg: &Config, m: &SdeManifest) {
    if let Ok(text) = serde_json::to_string_pretty(m) {
        let p = manifest_path(cfg);
        let tmp = p.with_extension("json.tmp");
        if fs::write(&tmp, text).is_ok() {
            let _ = fs::rename(tmp, p);
        }
    }
}

/// Port of ensureSDE: check the remote index and refresh only changed required tables.
/// Failures fall back to the cached tables when all required files already exist.
pub fn ensure_sde(cfg: &Config, user_agent: &str) -> Result<(), String> {
    download_tables(cfg, user_agent, &REQUIRED_TABLES)
}

/// Refresh only the requested tables (used by the stargate layout poller).
pub fn refresh_systems_from_sde(cfg: &Config, user_agent: &str) -> Result<Vec<System>, String> {
    download_tables(cfg, user_agent, &["mapSolarSystems", "mapStargates"])?;
    load_systems_from_sde(cfg)
}

fn download_tables(cfg: &Config, user_agent: &str, tables: &[&str]) -> Result<(), String> {
    let missing = tables
        .iter()
        .filter(|t| table_file(cfg, &[t]).is_none())
        .copied()
        .collect::<Vec<_>>();
    let client = match reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .user_agent(user_agent)
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            if missing.is_empty() { return Ok(()); }
            return Err(format!("failed to build SDE client: {e}"));
        }
    };
    let mut index: Option<SdeIndex> = None;
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_secs(1 << attempt));
        }
        match client.get(SDE_API_BASE).send() {
            Ok(resp) if resp.status().is_success() => match resp.json::<SdeIndex>() {
                Ok(idx) if !idx.release.is_empty() && !idx.tables.is_empty() => {
                    index = Some(idx);
                    break;
                }
                Ok(_) => last_err = "SDE index does not contain a release or tables".into(),
                Err(e) => last_err = format!("failed to decode SDE index: {e}"),
            },
            Ok(resp) => last_err = format!("HTTP {}", resp.status()),
            Err(e) => last_err = format!("failed to fetch SDE index: {e}"),
        }
    }
    let Some(index) = index else {
        if missing.is_empty() {
            return Ok(());
        }
        return Err(format!("failed to fetch SDE index and tables missing ({}): {last_err}", missing.join(", ")));
    };
    let previous = read_manifest(cfg);
    let mut manifest = SdeManifest {
        release: index.release.clone(),
        build_number: index.build_number,
        tables: previous.tables.clone(),
    };
    let _ = fs::create_dir_all(&cfg.sde_dir);
    for table in tables {
        let table = *table;
        let Some(info) = index.tables.get(table) else {
            return Err(format!("SDE table {table:?} not present in release {}", index.release));
        };
        let url = info.jsonl.as_ref().map(|j| j.url.clone()).unwrap_or_default();
        if url.is_empty() {
            return Err(format!("SDE table {table:?} has no JSONL URL"));
        }
        let dest = cfg.sde_dir.join(format!("{table}.jsonl"));
        if !info.version.is_empty()
            && previous.tables.get(table) == Some(&info.version)
            && dest.is_file()
            && fs::metadata(&dest).map(|m| m.len() > 0).unwrap_or(false)
        {
            manifest.tables.insert(table.to_string(), info.version.clone());
            continue;
        }
        if !url.starts_with("https://") {
            return Err(format!("refusing non-HTTPS SDE URL for {table}: {url}"));
        }
        match download_table(&client, &url, &dest) {
            Ok(()) => {
                manifest.tables.insert(table.to_string(), info.version.clone());
            }
            Err(e) => {
                if dest.is_file() && fs::metadata(&dest).map(|m| m.len() > 0).unwrap_or(false) {
                    // Use cached file.
                } else {
                    return Err(format!("failed to download SDE table {table}: {e}"));
                }
            }
        }
    }
    write_manifest(cfg, &manifest);
    Ok(())
}

fn download_table(client: &reqwest::blocking::Client, url: &str, dest: &Path) -> Result<(), String> {
    let mut resp = client.get(url).send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let tmp = dest.with_extension("jsonl.tmp");
    let mut out = File::create(&tmp).map_err(|e| format!("create temp file: {e}"))?;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = resp.read(&mut buf).map_err(|e| format!("read: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| format!("write: {e}"))?;
    }
    drop(out);
    fs::rename(&tmp, dest).map_err(|e| format!("rename: {e}"))?;
    Ok(())
}
