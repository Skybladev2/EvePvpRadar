use evepvpradar::auth;
use evepvpradar::cache::KillCache;
use evepvpradar::config::Config;
use evepvpradar::precalc::Precalc;
use evepvpradar::proximity::ProximityCache;
use evepvpradar::server::build_router;
use evepvpradar::state::{load_world, AppState};
use evepvpradar::insurgency::start_insurgency_refresher;
use evepvpradar::{mock, sde};
use std::sync::Arc;
use std::time::Duration;

fn main() {
    let cfg = Config::from_env();
    if cfg.log_level_debug {
        println!("Starting EvePvPRadar Rust backend (debug level)");
    }
    // Refresh SDE tables unless running offline with a corpus or mock mode.
    if !cfg.mock_data && cfg.corpus_path.is_none() {
        match sde::ensure_sde(&cfg, &cfg.user_agent) {
            Ok(()) => {}
            Err(e) => eprintln!("SDE initialization failed: {e}"),
        }
    }
    let (world, route) = match load_world(&cfg) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Failed to load world data: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "Loaded {} systems, {} stations, {} types, {} trade hubs, {} jump clone stations",
        world.systems_len(),
        world.stations_by_id.len(),
        world.types.len(),
        world.trade_hubs.len(),
        world.jump_clone_stations.len()
    );
    if cfg.mock_data {
        let (sigs, wh, eol) = mock::mock_thera_signatures();
        route.set_mock_thera_signatures(&sigs, &wh, &eol);
    }
    let precalc = Arc::new(Precalc::new());
    let proximity = Arc::new(ProximityCache::new());
    let cache = Arc::new(KillCache::new(&cfg.user_agent, cfg.mock_data || cfg.corpus_path.is_some()));
    {
        let world = world.clone();
        let route = route.clone();
        let precalc = precalc.clone();
        let proximity = proximity.clone();
        cache.set_on_kill(Arc::new(move |id, kill| {
            precalc.apply_killmail(&world, &route, &proximity, id, kill);
        }));
    }
    let state = AppState::new(cfg.clone(), world.clone(), route.clone(), precalc.clone(), proximity.clone(), cache.clone());
    {
        // Build the server-rendered tables off the request path, matching Go's
        // background "ready tables" rebuild. Requests serve the latest snapshot
        // immediately and never wait for ESI name lookups.
        let state = state.clone();
        std::thread::spawn(move || loop {
            state.rebuild_ready_if_dirty();
            std::thread::sleep(Duration::from_millis(250));
        });
    }
    {
        let weak = Arc::downgrade(&state);
        let world = world.clone();
        std::thread::spawn(move || {
            let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if let Some(s) = weak.upgrade() {
                    s.recalc_from_cache();
                }
            });
            start_insurgency_refresher(world, Some(cb));
        });
    }
    {
        // Bound OAuth state and session maps even when visitors abandon a login.
        let weak = Arc::downgrade(&state);
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(300));
            match weak.upgrade() {
                Some(state) => state.prune_auth_state(),
                None => return,
            }
        });
    }

    if let Some(path) = &cfg.corpus_path {
        match cache.load_corpus(path) {
            Ok(n) => println!("Loaded {n} killmails from corpus {}", path.display()),
            Err(e) => eprintln!("Failed to load corpus: {e}"),
        }
    } else if cfg.mock_data {
        let kills = mock::mock_kills(&world, 600);
        for k in &kills {
            cache.add_killmail(k.killmail_id, k.clone());
        }
        println!("Loaded {} mock killmails", kills.len());
    }

    if cfg.mock_data || cfg.corpus_path.is_some() {
        let kills = cache.get_recent_kills();
        precalc.rebuild(&world, &route, &proximity, &kills);
        // Corpus/mock data was loaded after the initial ready build; mark the
        // server-rendered tables stale so the background worker rebuilds them.
        state.invalidate_index_cache();
        cache.mark_warmup_complete();
    } else {
        // After the R2Z2 backfill merges the past hour, rebuild once.
        let world2 = world.clone();
        let route2 = route.clone();
        let precalc2 = precalc.clone();
        let proximity2 = proximity.clone();
        let cache2 = cache.clone();
        let state2 = state.clone();
        std::thread::spawn(move || {
            while !cache2.warmup_complete() {
                std::thread::sleep(Duration::from_millis(250));
            }
            let kills = cache2.get_recent_kills();
            precalc2.rebuild(&world2, &route2, &proximity2, &kills);
            state2.invalidate_index_cache();
            println!("Post-backfill recalculation complete: {} killmails", kills.len());
        });
    }

    if !cfg.mock_data && cfg.corpus_path.is_none() {
        let route = route.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(60));
            route.force_fetch_thera_signatures();
        });
        let weak = Arc::downgrade(&state);
        let interval = std::env::var("SDE_REFRESH_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(600);
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(interval));
            if let Some(state) = weak.upgrade() {
                match state.refresh_stargate_layout() {
                    Ok(true) => println!("SDE stargate layout changed; routing data rebuilt"),
                    Ok(false) => {}
                    Err(e) => eprintln!("SDE stargate refresh failed: {e}"),
                }
            } else {
                return;
            }
        });
    }

    cache.start();
    {
        let state = state.clone();
        cache.set_on_404(Arc::new(move || {
            let kills = state.cache.get_recent_kills();
            state.precalc.rebuild(&state.world, &state.route, &state.proximity, &kills);
            state.invalidate_index_cache();
        }));
    }

    let metrics_state = state.clone();
    let metrics_port = cfg.metrics_port;
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("metrics runtime");
        rt.block_on(async move {
            let app = axum::Router::new().route(
                "/metrics",
                axum::routing::get(move || {
                    let s = metrics_state.clone();
                    async move {
                        (
                            [(axum::http::header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
                            s.metrics.render(),
                        )
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind(("0.0.0.0", metrics_port)).await.expect("metrics listener");
            axum::serve(listener, app).await.ok();
        });
    });

    let port = cfg.port;
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    rt.block_on(async move {
        let app = build_router(state.clone()).layer(axum::middleware::from_fn(
            |req: axum::extract::Request, next: axum::middleware::Next| async move {
                let mut resp = next.run(req).await;
                let h = resp.headers_mut();
                h.insert("X-Content-Type-Options", axum::http::HeaderValue::from_static("nosniff"));
                h.insert("Referrer-Policy", axum::http::HeaderValue::from_static("strict-origin-when-cross-origin"));
                h.insert("X-Frame-Options", axum::http::HeaderValue::from_static("SAMEORIGIN"));
                h.insert("Cross-Origin-Opener-Policy", axum::http::HeaderValue::from_static("same-origin"));
                resp
            },
        ));
        let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.expect("listener");
        println!("Server is listening on port {port} (metrics on {metrics_port})...");
        axum::serve(listener, app).await.ok();
    });
    // Keep auth module linked for handlers that are used through `server`.
    let _ = auth::SESSION_COOKIE;
}
