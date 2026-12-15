use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;

pub struct Metrics {
    http_requests: Mutex<HashMap<(String, String), u64>>,
    pub new_unique_visitors: AtomicU64,
    pub cache_killmails: AtomicI64,
    pub cache_added: AtomicU64,
    pub proximity_cache_entries: AtomicI64,
    pub proximity_cache_invalidations: AtomicU64,
    pub lawless_systems: AtomicI64,
    visitors: Mutex<std::collections::HashSet<String>>,
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            http_requests: Mutex::new(HashMap::new()),
            new_unique_visitors: AtomicU64::new(0),
            cache_killmails: AtomicI64::new(0),
            cache_added: AtomicU64::new(0),
            proximity_cache_entries: AtomicI64::new(0),
            proximity_cache_invalidations: AtomicU64::new(0),
            lawless_systems: AtomicI64::new(0),
            visitors: Mutex::new(std::collections::HashSet::new()),
        }
    }

    pub fn record_request(&self, source: &str, status: u16) {
        let mut m = self.http_requests.lock().unwrap();
        *m.entry((source.to_string(), status.to_string())).or_insert(0) += 1;
    }

    pub fn record_site_root_visitor(&self, ip: &str, user_agent: &str) {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(ip.as_bytes());
        h.update(b"\n");
        h.update(user_agent.as_bytes());
        let key = format!("{:x}", h.finalize());
        let mut seen = self.visitors.lock().unwrap();
        if seen.len() > 200_000 {
            // Drop roughly half, matching the Go map-shedding behaviour.
            let drop_n = seen.len() / 2;
            let keys: Vec<String> = seen.iter().take(drop_n).cloned().collect();
            for k in keys {
                seen.remove(&k);
            }
        }
        if seen.insert(key) {
            self.new_unique_visitors.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("# HELP evepvpsearch_site_root_new_unique_visitors_total Total new unique visitors (IP + User-Agent) to site root\n");
        out.push_str("# TYPE evepvpsearch_site_root_new_unique_visitors_total counter\n");
        out.push_str(&format!("evepvpsearch_site_root_new_unique_visitors_total {}\n", self.new_unique_visitors.load(Ordering::Relaxed)));
        out.push_str("# HELP evepvpsearch_http_requests_total Total HTTP requests by source and status code\n");
        out.push_str("# TYPE evepvpsearch_http_requests_total counter\n");
        {
            let m = self.http_requests.lock().unwrap();
            for ((source, status), n) in m.iter() {
                out.push_str(&format!(
                    "evepvpsearch_http_requests_total{{source=\"{source}\",status_code=\"{status}\"}} {n}\n"
                ));
            }
        }
        out.push_str("# HELP zkillboard_cache_killmail_cache_size Current number of killmails in cache\n");
        out.push_str("# TYPE zkillboard_cache_killmail_cache_size gauge\n");
        out.push_str(&format!("zkillboard_cache_killmail_cache_size {}\n", self.cache_killmails.load(Ordering::Relaxed)));
        out.push_str("# HELP zkillboard_cache_killmail_cache_added_total Total number of killmails added to cache\n");
        out.push_str("# TYPE zkillboard_cache_killmail_cache_added_total counter\n");
        out.push_str(&format!("zkillboard_cache_killmail_cache_added_total {}\n", self.cache_added.load(Ordering::Relaxed)));
        out.push_str("# HELP evepvpsearch_proximity_route_cache_entries Current number of entries in proximity route cache\n");
        out.push_str("# TYPE evepvpsearch_proximity_route_cache_entries gauge\n");
        out.push_str(&format!("evepvpsearch_proximity_route_cache_entries {}\n", self.proximity_cache_entries.load(Ordering::Relaxed)));
        out.push_str("# HELP evepvpsearch_proximity_route_cache_invalidations_total Total number of full proximity route cache invalidations\n");
        out.push_str("# TYPE evepvpsearch_proximity_route_cache_invalidations_total counter\n");
        out.push_str(&format!("evepvpsearch_proximity_route_cache_invalidations_total {}\n", self.proximity_cache_invalidations.load(Ordering::Relaxed)));
        out.push_str("# HELP evepvpsearch_lawless_systems Current number of lawless systems\n");
        out.push_str("# TYPE evepvpsearch_lawless_systems gauge\n");
        out.push_str(&format!("evepvpsearch_lawless_systems {}\n", self.lawless_systems.load(Ordering::Relaxed)));
        out
    }
}
