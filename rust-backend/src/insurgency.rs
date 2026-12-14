use crate::world::World;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const INSURGENCY_URL: &str = "https://www.eveonline.com/api/warzone/insurgency";
const MIN_REFRESH: Duration = Duration::from_secs(60);
const DEFAULT_REFRESH: Duration = Duration::from_secs(60);
const LAWLESS_STATE: i32 = 5;

#[derive(Deserialize)]
struct Campaign {
    #[serde(default)]
    insurgencies: Vec<Insurgency>,
}
#[derive(Deserialize)]
struct Insurgency {
    #[serde(rename = "corruptionState", default)]
    corruption_state: i32,
    #[serde(rename = "solarSystem", default)]
    solar_system: SolarSystem,
}
#[derive(Default, Deserialize)]
struct SolarSystem {
    #[serde(default)]
    id: i32,
}

pub fn parse_lawless_systems(body: &[u8]) -> Result<HashMap<i32, bool>, String> {
    let campaigns: Vec<Campaign> = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let mut out = HashMap::new();
    for c in campaigns {
        for i in c.insurgencies {
            if i.corruption_state == LAWLESS_STATE && i.solar_system.id != 0 {
                out.insert(i.solar_system.id, true);
            }
        }
    }
    Ok(out)
}

fn refresh_from_headers(headers: &reqwest::header::HeaderMap) -> Duration {
    let mut refresh = DEFAULT_REFRESH;
    if let Some(cc) = headers.get("Cache-Control").and_then(|v| v.to_str().ok()) {
        for directive in cc.split(',') {
            let d = directive.trim().to_lowercase();
            let value = d.strip_prefix("s-maxage=").or_else(|| d.strip_prefix("max-age="));
            if let Some(v) = value {
                if let Ok(secs) = v.parse::<u64>() {
                    if secs > 0 {
                        let dur = Duration::from_secs(secs);
                        if dur > refresh {
                            refresh = dur;
                        }
                    }
                }
            }
        }
    }
    if refresh < MIN_REFRESH { MIN_REFRESH } else { refresh }
}

pub fn start_insurgency_refresher(
    world: Arc<World>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let offline = std::env::var("KILL_CORPUS").map(|v| !v.is_empty()).unwrap_or(false);
    if offline && !world.mock_data {
        return;
    }
    if world.mock_data {
        let mut m = HashMap::new();
        m.insert(30002813, true);
        m.insert(50000007, true);
        world.set_lawless(m);
        world.set_lawless_available(true);
        return;
    }
    std::thread::spawn(move || loop {
        let delay = refresh_once(&world, on_change.as_ref());
        std::thread::sleep(delay);
    });
}

fn refresh_once(world: &World, on_change: Option<&Arc<dyn Fn() + Send + Sync>>) -> Duration {
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
    else {
        world.set_lawless(HashMap::new());
        world.set_lawless_available(false);
        return DEFAULT_REFRESH;
    };
    let Ok(resp) = client
        .get(INSURGENCY_URL)
        .header("User-Agent", &world.user_agent)
        .header("X-User-Agent", &world.user_agent)
        .send()
    else {
        world.set_lawless(HashMap::new());
        world.set_lawless_available(false);
        return DEFAULT_REFRESH;
    };
    let refresh = refresh_from_headers(resp.headers());
    if !resp.status().is_success() {
        world.set_lawless(HashMap::new());
        world.set_lawless_available(false);
        return refresh;
    }
    let Ok(body) = resp.bytes() else {
        world.set_lawless(HashMap::new());
        world.set_lawless_available(false);
        return refresh;
    };
    match parse_lawless_systems(&body) {
        Ok(m) => {
            if world.set_lawless(m) {
                if let Some(cb) = on_change {
                    cb();
                }
            }
            world.set_lawless_available(true);
        }
        Err(_) => {
            if world.set_lawless(HashMap::new()) {
                if let Some(cb) = on_change {
                    cb();
                }
            }
            world.set_lawless_available(false);
        }
    }
    refresh
}
