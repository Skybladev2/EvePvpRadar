use evepvpradar::cache::KillCache;
use evepvpradar::config::Config;
use evepvpradar::precalc::{merge_highsec_kills, Precalc};
use evepvpradar::proximity::{ProximityCache, MAX_RANGE_JUMPS};
use evepvpradar::render::{render_html_table_with_names, RenderCtx};
use evepvpradar::route::RouteFinder;
use evepvpradar::sde;
use evepvpradar::state::load_world;
use std::collections::HashMap;
use std::time::Instant;

fn bench<F: FnMut()>(name: &str, iters: u32, mut f: F) {
    // Warm up once.
    f();
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    println!(
        "{name:<38} {:>12.3} ms/op  ({iters} iters, {:.3} s total)",
        elapsed.as_secs_f64() * 1000.0 / iters as f64,
        elapsed.as_secs_f64()
    );
}

fn main() {
    std::env::set_var("MOCK_DATA", "1");
    // Keep the route benchmark deterministic: no live EVE Scout fetch.
    std::env::set_var("KILL_CORPUS", "1");
    let cfg = Config::from_env();
    let (world, route) = match load_world(&cfg) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("load_world: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "rust backend: {} systems, {} stations, {} types",
        world.systems_len(),
        world.stations_by_id.len(),
        world.types.len()
    );
    let corpus_path = std::env::var("BENCH_CORPUS").unwrap_or_else(|_| "../benchdata/kills.json".to_string());
    {
        let mut sigs = HashMap::new();
        for (i, id) in [30000142, 30002187, 30002510, 30002813, 30002440, 30004046].iter().enumerate() {
            sigs.insert(*id, format!("SIG-{i}"));
        }
        route.set_mock_thera_signatures(&sigs, &HashMap::new(), &HashMap::new());
    }
    let cache = KillCache::new(&cfg.user_agent, true);
    let n = match cache.load_corpus(std::path::Path::new(&corpus_path)) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("corpus {corpus_path}: {e}");
            std::process::exit(1);
        }
    };
    let kills = cache.get_recent_kills();
    println!("corpus: {n} killmails from {corpus_path}");

    let snapshot = world.snapshot();
    let mut sources: Vec<i32> = snapshot
        .systems
        .iter()
        .filter(|s| s.security < 0.45 && !s.stargates.is_empty())
        .map(|s| s.system_id)
        .collect();
    sources.sort_unstable();
    sources = sources.into_iter().step_by(37).take(128).collect();

    bench("startup: systems + graph build", 20, || {
        let systems = sde::load_generated_systems(&cfg).expect("systems");
        let rf = RouteFinder::new(&systems, &cfg.user_agent);
        std::hint::black_box(rf);
    });

    let route_ref = route.clone();
    let sources2 = sources.clone();
    bench("route: shortest paths from (65x, 15j)", 100, || {
        for i in 0..65 {
            let src = sources2[i % sources2.len()];
            let _ = route_ref.find_shortest_paths_from(src, MAX_RANGE_JUMPS);
        }
    });

    let route3 = route.clone();
    let sources3 = sources.clone();
    bench("route: shortest with Thera (32x)", 100, || {
        for (i, src) in sources3.iter().enumerate().take(32) {
            let to = sources3[(i * 7 + 3) % sources3.len()];
            let _ = route3.find_shortest_route_with_thera(*src, to, MAX_RANGE_JUMPS);
        }
    });

    let precalc_kills = kills.clone();
    let world2 = world.clone();
    let route2 = route.clone();
    bench("precalc: rebuild from corpus", 3, || {
        let proximity = ProximityCache::new();
        let precalc = Precalc::new();
        precalc.rebuild(&world2, &route2, &proximity, &precalc_kills);
        std::hint::black_box(precalc);
    });

    // Render setup: one warm precalc, then repeated table rendering.
    let proximity = ProximityCache::new();
    let precalc = Precalc::new();
    precalc.rebuild(&world, &route, &proximity, &kills);
    let mut result = precalc.get_near_trade_hubs_result(&world, &route);
    merge_highsec_kills(&mut result, &precalc, &world, &route, &proximity);
    result.sort_by(|a, b| a.weight.partial_cmp(&b.weight).unwrap_or(std::cmp::Ordering::Equal));
    let systems_with_kills = precalc.get_systems_with_precalculated_kills(&world);
    let mut ids = Vec::new();
    for s in &result {
        for kill in s.recent_kills.iter().take(3) {
            for a in &kill.attackers {
                if a.character_id != 0 {
                    ids.push(a.character_id);
                }
            }
        }
    }
    let (names, errors) = world.resolve_character_names(&ids);
    let ctx = RenderCtx { world: &world, cfg: &cfg, character_names: names, character_errors: errors };
    println!("render set: {} systems", result.len());
    bench("render: near trade hubs table", 30, || {
        let out = render_html_table_with_names(&result, "near_trade_hubs", &ctx, "", &systems_with_kills);
        std::hint::black_box(out);
    });

    // Avoid an unused warning for HashMap in older builds.
    let _: HashMap<i32, i32> = HashMap::new();
}
