#!/usr/bin/env python3
"""Generate a deterministic benchmark kill corpus from the local SDE data.

Times are stored as offsets from "now" so both the Go and Rust benchmarks
exercise the same one-hour retention window at run time.
"""
import json
import os
import random
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BACKEND = os.path.join(HERE, "..", "backend")

with open(os.path.join(BACKEND, "generated", "systems.json"), encoding="utf-8") as f:
    systems = json.load(f)

stations_by_system = {}
with open(os.path.join(BACKEND, "sde", "npcStations.jsonl"), encoding="utf-8") as f:
    for line in f:
        line = line.strip()
        if not line:
            continue
        rec = json.loads(line)
        sid = rec.get("solarSystemID")
        if sid:
            stations_by_system.setdefault(sid, []).append(rec)

rng = random.Random(20261214)
ships = [587, 621, 638, 648, 22440, 1194, 11198, 17703, 23911, 33468]
weapons = [0, 0, 0, 2977, 3178]

lowsec_nullsec = [s for s in systems if s["security"] < 0.45 and s.get("stargates")]
highsec_station = [s for s in systems if s["security"] >= 0.45 and s.get("stargates") and s["system_id"] in stations_by_system]
thera = [s for s in systems if s["system_id"] == 31000005]

lowsec_nullsec.sort(key=lambda s: s["system_id"])
highsec_station.sort(key=lambda s: s["system_id"])

chosen_low = lowsec_nullsec[::17][:280]
chosen_high = highsec_station[::11][:110]

entries = []
kid = 300000000

def add(system, location_id, pos, victim_ship, victim_char, victim_faction,
        atk_count, atk_ship, atk_char, atk_faction, offset, npc_only=False):
    global kid
    kid += 1
    entries.append({
        "killmail_id": kid,
        "system_id": system["system_id"],
        "location_id": location_id,
        "kill_offset_seconds": offset,
        "victim_position": [round(x, 1) for x in pos],
        "victim_ship_type_id": victim_ship,
        "victim_character_id": victim_char,
        "victim_faction_id": victim_faction,
        "attacker_ship_type_id": atk_ship,
        "attacker_weapon_type_id": rng.choice(weapons),
        "attacker_character_id": atk_char,
        "attacker_faction_id": atk_faction,
        "attacker_count": atk_count,
        "npc_only": npc_only,
        "zkb_npc": npc_only,
    })

for sysrec in chosen_low:
    gates = sysrec["stargates"]
    for j in range(9):
        gate = gates[(j * 3) % len(gates)]
        gp = gate["position"]
        # Within 1000 km (1e6 m) of the gate.
        off = [rng.uniform(-500000, 500000) for _ in range(3)]
        count = 1 if j < 4 else (6 if j < 8 else 14)
        add(sysrec, gate["id"], [gp[0]+off[0], gp[1]+off[1], gp[2]+off[2]],
            rng.choice(ships), 90000000 + kid, 0, count, rng.choice(ships),
            80000000 + kid, 0, 60 + (kid * 7) % 3300)

for sysrec in chosen_high:
    st = stations_by_system[sysrec["system_id"]][0]
    sp = st["position"]
    for j in range(3):
        # Militia-vs-militia station kill: valid highsec bucket.
        add(sysrec, st["stationID"], [sp["x"], sp["y"], sp["z"]],
            rng.choice(ships), 90000000 + kid, 500001, 1 + j, rng.choice(ships),
            80000000 + kid, 500004, 120 + (kid * 5) % 3000)

for _ in range(4):
    for sysrec in thera:
        for j in range(10):
            add(sysrec, 60015149 + (j % 2), [rng.uniform(-2e10, 2e10) for _ in range(3)],
                rng.choice(ships), 90000000 + kid, 0, 1, 541, 80000000 + kid, 0,
                90 + (kid * 3) % 3000)

# Invalid highsec kills keep the validation branch exercised.
invalid = [s for s in highsec_station[::3] if s["system_id"] not in stations_by_system]
for sysrec in invalid[:120]:
    gate = sysrec["stargates"][0]
    gp = gate["position"]
    add(sysrec, gate["id"], [gp[0]+5e6, gp[1]+5e6, gp[2]+5e6],
        rng.choice(ships), 90000000 + kid, 0, 1, rng.choice(ships), 80000000 + kid, 0,
        200 + (kid * 2) % 2500)

out = os.path.join(HERE, "kills.json")
with open(out, "w", encoding="utf-8") as f:
    json.dump(entries, f, separators=(",", ":"))
print(f"wrote {len(entries)} kills to {out}")
