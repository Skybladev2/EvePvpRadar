use crate::models::{
    CachedKillmail, ESIAttacker, ESIPosition, ESIVictim, ZKillboardKill, ZKillboardKillInfo,
};
use crate::util::{format_kill_time, now_unix, parse_kill_time};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

pub const R2Z2_BASE: &str = "https://r2z2.zkillboard.com/ephemeral";

pub struct KillCache {
    kills: RwLock<HashMap<i32, CachedKillmail>>,
    warmup_complete: AtomicBool,
    pub user_agent: String,
    on_kill: Mutex<Option<Arc<dyn Fn(i32, &CachedKillmail) + Send + Sync>>>,
    stream_has_new_kills: AtomicBool,
    on_404: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    mock: bool,
}

impl KillCache {
    pub fn new(user_agent: &str, mock: bool) -> Self {
        Self {
            kills: RwLock::new(HashMap::new()),
            warmup_complete: AtomicBool::new(false),
            user_agent: user_agent.to_string(),
            on_kill: Mutex::new(None),
            stream_has_new_kills: AtomicBool::new(false),
            on_404: Mutex::new(None),
            mock,
        }
    }

    pub fn set_on_kill(&self, cb: Arc<dyn Fn(i32, &CachedKillmail) + Send + Sync>) {
        *self.on_kill.lock().unwrap() = Some(cb);
    }

    pub fn set_on_404(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self.on_404.lock().unwrap() = Some(cb);
    }

    pub fn mark_warmup_complete(&self) {
        self.warmup_complete.store(true, Ordering::Release);
    }

    pub fn warmup_complete(&self) -> bool {
        self.warmup_complete.load(Ordering::Acquire)
    }

    pub fn add_killmail(&self, id: i32, kill: CachedKillmail) {
        self.kills.write().unwrap().insert(id, kill);
    }

    pub fn insert_stream(&self, id: i32, kill: CachedKillmail) -> CachedKillmail {
        self.kills.write().unwrap().insert(id, kill.clone());
        kill
    }

    pub fn get_recent_kills(&self) -> Vec<CachedKillmail> {
        let data = self.kills.read().unwrap();
        let one_hour_ago = now_unix() - 3600;
        let mut out: Vec<CachedKillmail> = data
            .values()
            .filter(|k| parse_kill_time(&k.killmail_time).map(|t| t > one_hour_ago).unwrap_or(false))
            .cloned()
            .collect();
        out.sort_by(|a, b| b.killmail_id.cmp(&a.killmail_id));
        out
    }

    pub fn len(&self) -> usize {
        self.kills.read().unwrap().len()
    }

    /// Optional offline corpus mode used by benchmarks and local development.
    pub fn load_corpus(&self, path: &std::path::Path) -> Result<usize, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let entries: Vec<CorpusKill> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let now = std::env::var("KILL_CORPUS_BASE_UNIX")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or_else(now_unix);
        let mut map = self.kills.write().unwrap();
        for e in entries {
            let kill_time = format_kill_time(now - e.kill_offset_seconds);
            let victim_pos = e.victim_position.map(|p| ESIPosition { x: p[0], y: p[1], z: p[2] });
            let victim = ESIVictim {
                character_id: e.victim_character_id,
                faction_id: e.victim_faction_id,
                ship_type_id: e.victim_ship_type_id,
                position: victim_pos,
                ..Default::default()
            };
            let n_attackers = e.attacker_count.max(1);
            let mut attackers = Vec::with_capacity(n_attackers as usize);
            for i in 0..n_attackers {
                attackers.push(ESIAttacker {
                    character_id: if e.attacker_character_id == 0 { 0 } else { e.attacker_character_id + i },
                    faction_id: if i == 0 { e.attacker_faction_id } else { 0 },
                    ship_type_id: e.attacker_ship_type_id,
                    weapon_type_id: e.attacker_weapon_type_id,
                    final_blow: i == 0,
                    ..Default::default()
                });
            }
            let zkb = ZKillboardKill {
                killmail_id: e.killmail_id,
                zkb: ZKillboardKillInfo {
                    location_id: e.location_id,
                    npc: e.zkb_npc,
                    ..Default::default()
                },
            };
            map.insert(
                e.killmail_id,
                CachedKillmail {
                    killmail_id: e.killmail_id,
                    killmail_time: kill_time,
                    victim,
                    attackers: if e.npc_only { Vec::new() } else { attackers },
                    zkb,
                    solar_system_id: e.system_id,
                    ..Default::default()
                },
            );
        }
        Ok(map.len())
    }

    /// Start the R2Z2 stream poller (no-op in mock/corpus mode).
    pub fn start(self: &Arc<Self>) {
        if self.mock {
            return;
        }
        let this = Arc::clone(self);
        std::thread::spawn(move || this.poll_r2z2());
    }

    fn poll_r2z2(self: Arc<Self>) {
        let client = match reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(&self.user_agent)
            .build()
        {
            Ok(c) => c,
            Err(_) => return,
        };
        let mut degraded = false;
        let sequence = loop {
            let url = format!("{R2Z2_BASE}/sequence.json");
            let mut retry = Duration::from_secs(30);
            match client
                .get(&url)
                .header("User-Agent", &self.user_agent)
                .header("X-User-Agent", &self.user_agent)
                .send()
            {
                Ok(r) if r.status().is_success() => match r.json::<serde_json::Value>() {
                    Ok(v) => break v.get("sequence").and_then(|s| s.as_i64()).unwrap_or(0),
                    Err(e) => eprintln!("sequence.json parse failed: {e}"),
                },
                Ok(r) => {
                    if let Some(secs) = r
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok())
                    {
                        retry = Duration::from_secs(secs.clamp(1, 3600));
                    }
                    eprintln!("sequence.json returned HTTP {} (retrying in {}s)", r.status(), retry.as_secs());
                }
                Err(e) => eprintln!("sequence.json request failed: {e}"),
            }
            if !degraded {
                degraded = true;
                // Serve the site without live killmails rather than staying
                // not-ready while R2Z2 is unreachable or rate limiting us.
                eprintln!("R2Z2 unavailable; starting in degraded mode and retrying in background");
                self.mark_warmup_complete();
            }
            std::thread::sleep(retry);
        };
        let sleep_between = env_ms("R2Z2_SLEEP_BETWEEN_MS", 100);
        let sleep_on_404 = env_ms("R2Z2_SLEEP_ON_404_MS", 6000);
        let max_backfill = std::env::var("MAX_BACKFILL_KILLMAILS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(700);

        // Backfill the past hour in a background thread, buffered until complete.
        {
            let this = Arc::clone(&self);
            let client = client.clone();
            std::thread::spawn(move || {
                let cutoff = now_unix() - 3600;
                let mut buffer = HashMap::new();
                let mut seq = sequence - 1;
                let mut iterations = 0;
                while seq > 0 && iterations < max_backfill as i64 {
                    iterations += 1;
                    let (km, status) = this.fetch_one(&client, seq);
                    std::thread::sleep(sleep_between);
                    match status {
                        404 => break,
                        200 => {
                            if let Some(km) = km {
                                if let Some(t) = parse_kill_time(&km.killmail_time) {
                                    if t >= cutoff && !is_jspace(km.solar_system_id) {
                                        buffer.insert(km.killmail_id, km);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                    seq -= 1;
                }
                if !buffer.is_empty() {
                    let mut data = this.kills.write().unwrap();
                    for (id, km) in buffer {
                        data.insert(id, km);
                    }
                }
                this.mark_warmup_complete();
            });
        }

        let mut seq = sequence;
        loop {
            let (km, status) = self.fetch_one(&client, seq);
            match status {
                404 => {
                    if self.stream_has_new_kills.swap(false, Ordering::AcqRel) {
                        if let Some(cb) = self.on_404.lock().unwrap().clone() {
                            cb();
                        }
                    }
                    std::thread::sleep(sleep_on_404);
                    continue;
                }
                200 => {
                    if let Some(km) = km {
                        if is_jspace(km.solar_system_id) {
                            seq += 1;
                            std::thread::sleep(sleep_between);
                            continue;
                        }
                        self.stream_has_new_kills.store(true, Ordering::Release);
                        let id = km.killmail_id;
                        let cached = self.insert_stream(id, km);
                        if let Some(cb) = self.on_kill.lock().unwrap().clone() {
                            cb(id, &cached);
                        }
                    }
                    seq += 1;
                    std::thread::sleep(sleep_between);
                }
                429 => {
                    std::thread::sleep(Duration::from_secs(60));
                }
                _ => {
                    std::thread::sleep(Duration::from_secs(10));
                }
            }
        }
    }

    fn fetch_one(&self, client: &reqwest::blocking::Client, seq: i64) -> (Option<CachedKillmail>, u16) {
        let url = format!("{R2Z2_BASE}/{seq}.json");
        let resp = match client
            .get(&url)
            .header("User-Agent", &self.user_agent)
            .header("X-User-Agent", &self.user_agent)
            .send()
        {
            Ok(r) => r,
            Err(_) => return (None, 0),
        };
        let code = resp.status().as_u16();
        if code != 200 {
            return (None, code);
        }
        let Ok(v) = resp.json::<serde_json::Value>() else { return (None, code) };
        let esi = v.get("esi").cloned().unwrap_or(serde_json::Value::Null);
        let killmail_id = v
            .get("killmail_id")
            .and_then(|x| x.as_i64())
            .or_else(|| esi.get("killmail_id").and_then(|x| x.as_i64()))
            .unwrap_or(0) as i32;
        let killmail_time = esi.get("killmail_time").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let solar_system_id = esi.get("solar_system_id").and_then(|x| x.as_i64()).unwrap_or(0) as i32;
        let victim: ESIVictim = serde_json::from_value(esi.get("victim").cloned().unwrap_or(serde_json::Value::Null))
            .unwrap_or_default();
        let attackers: Vec<ESIAttacker> = serde_json::from_value(
            esi.get("attackers").cloned().unwrap_or(serde_json::Value::Array(vec![])),
        )
        .unwrap_or_default();
        let zkb_info: ZKillboardKillInfo =
            serde_json::from_value(v.get("zkb").cloned().unwrap_or(serde_json::Value::Null)).unwrap_or_default();
        let hashes = v.get("hash").and_then(|h| h.as_str()).unwrap_or("").to_string();
        let _ = hashes;
        (
            Some(CachedKillmail {
                killmail_id,
                killmail_time,
                victim,
                attackers,
                zkb: ZKillboardKill { killmail_id, zkb: zkb_info },
                solar_system_id,
                ..Default::default()
            }),
            code,
        )
    }
}

fn is_jspace(system_id: i32) -> bool {
    if system_id == 31000005 {
        return false;
    }
    (31_000_000..=31_999_999).contains(&system_id)
}

fn env_ms(key: &str, default: u64) -> Duration {
    let ms = std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default);
    Duration::from_millis(ms)
}

#[derive(Deserialize)]
pub struct CorpusKill {
    pub killmail_id: i32,
    pub system_id: i32,
    pub location_id: i32,
    pub kill_offset_seconds: i64,
    pub victim_position: Option<[f64; 3]>,
    #[serde(default)]
    pub victim_ship_type_id: i32,
    #[serde(default)]
    pub victim_character_id: i32,
    #[serde(default)]
    pub victim_faction_id: i32,
    #[serde(default)]
    pub attacker_ship_type_id: i32,
    #[serde(default)]
    pub attacker_weapon_type_id: i32,
    #[serde(default)]
    pub attacker_character_id: i32,
    #[serde(default)]
    pub attacker_faction_id: i32,
    #[serde(default)]
    pub attacker_count: i32,
    #[serde(default)]
    pub npc_only: bool,
    #[serde(default)]
    pub zkb_npc: bool,
}
