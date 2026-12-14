package main

import (
	"encoding/json"
	"fmt"
	"os"
	"time"

	zkillboardcache "evepvpsearch/zkillboard-cache"
)

// benchCorpusKill is the shared offline corpus schema used by the Go/Rust
// performance harnesses. Timestamps are offsets from process start so both
// implementations process the same one-hour retention window.
type benchCorpusKill struct {
	KillmailID          int       `json:"killmail_id"`
	SystemID            int       `json:"system_id"`
	LocationID          int       `json:"location_id"`
	KillOffsetSeconds   int64     `json:"kill_offset_seconds"`
	VictimPosition      []float64 `json:"victim_position"`
	VictimShipTypeID    int       `json:"victim_ship_type_id"`
	VictimCharacterID   int       `json:"victim_character_id"`
	VictimFactionID     int       `json:"victim_faction_id"`
	AttackerShipTypeID  int       `json:"attacker_ship_type_id"`
	AttackerWeaponTypeID int      `json:"attacker_weapon_type_id"`
	AttackerCharacterID int       `json:"attacker_character_id"`
	AttackerFactionID   int       `json:"attacker_faction_id"`
	AttackerCount       int       `json:"attacker_count"`
	NPCOonly            bool      `json:"npc_only"`
	ZKBNPC              bool      `json:"zkb_npc"`
}

// loadBenchCorpus reads the JSON corpus and converts it to cached killmails.
func loadBenchCorpus(path string) ([]zkillboardcache.CachedKillmail, error) {
	raw, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	var entries []benchCorpusKill
	if err := json.Unmarshal(raw, &entries); err != nil {
		return nil, err
	}
	now := time.Now()
	out := make([]zkillboardcache.CachedKillmail, 0, len(entries))
	for _, e := range entries {
		k := zkillboardcache.CachedKillmail{
			KillmailID:    e.KillmailID,
			KillmailTime:  now.Add(-time.Duration(e.KillOffsetSeconds) * time.Second).UTC().Format("2006-01-02T15:04:05Z"),
			SolarSystemID: e.SystemID,
			Victim: zkillboardcache.ESIVictim{
				CharacterID: e.VictimCharacterID,
				FactionID:   e.VictimFactionID,
				ShipTypeID:  e.VictimShipTypeID,
			},
			ZKBInfo: zkillboardcache.ZKillboardKill{
				KillmailID: e.KillmailID,
				ZKB: zkillboardcache.ZKillboardKillInfo{
					LocationID: e.LocationID,
					NPC:        e.ZKBNPC,
				},
			},
		}
		if len(e.VictimPosition) == 3 {
			k.Victim.Position = &struct {
				X float64 `json:"x"`
				Y float64 `json:"y"`
				Z float64 `json:"z"`
			}{X: e.VictimPosition[0], Y: e.VictimPosition[1], Z: e.VictimPosition[2]}
		}
		if !e.NPCOonly {
			n := e.AttackerCount
			if n < 1 {
				n = 1
			}
			for i := 0; i < n; i++ {
				ac := e.AttackerCharacterID
				if ac != 0 {
					ac += i
				}
				fid := 0
				if i == 0 {
					fid = e.AttackerFactionID
				}
				k.Attackers = append(k.Attackers, zkillboardcache.ESIAttacker{
					CharacterID:  ac,
					FactionID:    fid,
					ShipTypeID:   e.AttackerShipTypeID,
					WeaponTypeID: e.AttackerWeaponTypeID,
					FinalBlow:    i == 0,
				})
			}
		}
		out = append(out, k)
	}
	return out, nil
}

// loadBenchCorpusIntoCache adds every corpus killmail to the live cache and
// returns the parsed set. Used by the server's offline benchmark mode.
func loadBenchCorpusIntoCache(path string) (int, error) {
	kills, err := loadBenchCorpus(path)
	if err != nil {
		return 0, err
	}
	for i := range kills {
		killmailCache.AddKillmail(kills[i].KillmailID, &kills[i])
	}
	return len(kills), nil
}

func benchCorpusSummary(path string) string {
	kills, err := loadBenchCorpus(path)
	if err != nil {
		return fmt.Sprintf("corpus error: %v", err)
	}
	return fmt.Sprintf("corpus: %d killmails from %s", len(kills), path)
}
