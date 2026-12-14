use crate::models::{CachedKillmail, ESIAttacker, ESIPosition, ESIVictim, ZKillboardKill, ZKillboardKillInfo};
use crate::util::format_kill_time;
use crate::world::World;
use std::collections::HashMap;

/// Deterministic mock kill corpus for MOCK_DATA mode. Mirrors the Go mock data's
/// purpose (drive every UI branch) without copying its hand-written fixture list.
pub fn mock_kills(world: &World, count: usize) -> Vec<CachedKillmail> {
    let snapshot = world.snapshot();
    let mut candidates: Vec<&crate::models::System> = snapshot
        .systems
        .iter()
        .map(|s| s.as_ref())
        .filter(|s| !s.stargates.is_empty() && s.system_id < 31_000_000)
        .collect();
    candidates.sort_by_key(|s| s.system_id);
    let now = crate::util::now_unix();
    let ships = [587, 621, 638, 648, 22440, 1194];
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let sys = candidates[(i * 7919) % candidates.len()];
        let gate = &sys.stargates[i % sys.stargates.len()];
        let fighter = ships[i % ships.len()];
        let victim_ship = ships[(i + 3) % ships.len()];
        let faction = if i % 5 == 0 { 500001 } else { 0 };
        let attacker_faction = if i % 5 == 0 { 500004 } else if i % 7 == 0 { 500010 } else { 0 };
        let offset = 60 + (i as i64 * 37) % 3200;
        out.push(CachedKillmail {
            killmail_id: 200_000_000 + i as i32,
            killmail_time: format_kill_time(now - offset),
            victim: ESIVictim {
                character_id: 90_000_000 + i as i32,
                faction_id: faction,
                ship_type_id: victim_ship,
                position: Some(ESIPosition {
                    x: gate.position[0] + 1000.0,
                    y: gate.position[1] + 2000.0,
                    z: gate.position[2] + 3000.0,
                }),
                ..Default::default()
            },
            attackers: vec![ESIAttacker {
                character_id: 80_000_000 + i as i32,
                faction_id: attacker_faction,
                ship_type_id: fighter,
                weapon_type_id: 0,
                final_blow: true,
                ..Default::default()
            }],
            zkb: ZKillboardKill {
                killmail_id: 200_000_000 + i as i32,
                zkb: ZKillboardKillInfo {
                    location_id: gate.id,
                    ..Default::default()
                },
            },
            solar_system_id: sys.system_id,
            ..Default::default()
        });
    }
    out
}

pub fn mock_thera_signatures() -> (HashMap<i32, String>, HashMap<i32, String>, HashMap<i32, bool>) {
    let mut sigs = HashMap::new();
    for (i, id) in [30002440, 30004046, 30002813, 30000142].iter().enumerate() {
        sigs.insert(*id, format!("ABC-{i:03}"));
    }
    (sigs, HashMap::new(), HashMap::new())
}
