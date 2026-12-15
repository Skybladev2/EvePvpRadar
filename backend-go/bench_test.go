package main

import (
	"container/list"
	"encoding/json"
	"io"
	"log"
	"os"
	"sort"
	"sync"
	"testing"

	"evepvpsearch/routefinder"
	zkillboardcache "evepvpsearch/zkillboard-cache"
)

var benchOnce sync.Once
var benchKills []zkillboardcache.CachedKillmail
var benchSources []int
var benchTargets []int

func benchSetup(b *testing.B) {
	b.Helper()
	benchOnce.Do(func() {
		mockData = true
		initMilitiaMaps()
		logFile = io.Discard
		log.SetOutput(io.Discard)
		parseSystems(io.Discard)
		loadStations(io.Discard)
		parseGroups(io.Discard)
		parseTypes(io.Discard)
		parseTypeToGroup(io.Discard)
		loadTradeHubs(io.Discard)
		loadJumpCloneStations(io.Discard)
		globalRouteFinder = routefinder.NewRouteFinder(convertSystemsToRoutefinder(currentSystems()))
		sigs := map[int]string{
			30000142: "JITA-1", 30002187: "AMAR-2", 30002510: "RENS-3",
			30002813: "TAMA-4", 30002440: "BWF5-5", 30004046: "F7C6-6",
		}
		globalRouteFinder.SetMockTheraSignaturesWithWhType(sigs, nil, nil)
		var err error
		benchKills, err = loadBenchCorpus("../benchdata/kills.json")
		if err != nil {
			b.Fatalf("corpus: %v", err)
		}
		// Deterministic subset of systems for route workloads.
		var candidates []int
		for _, s := range currentSystems() {
			if s.Security < 0.45 && len(s.Stargates) > 0 {
				candidates = append(candidates, s.SystemID)
			}
		}
		sort.Ints(candidates)
		for i := 0; i < len(candidates); i += 37 {
			benchSources = append(benchSources, candidates[i])
		}
		if len(benchSources) > 128 {
			benchSources = benchSources[:128]
		}
		benchTargets = append(benchTargets, benchSources...)
	})
}

func BenchmarkStartupLoadSystems(b *testing.B) {
	benchSetup(b)
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		f, err := os.Open("generated/systems.json")
		if err != nil {
			b.Fatal(err)
		}
		var systems []System
		if err := json.NewDecoder(f).Decode(&systems); err != nil {
			b.Fatal(err)
		}
		f.Close()
		rf := routefinder.NewRouteFinder(convertSystemsToRoutefinder(systems))
		if rf == nil {
			b.Fatal("nil routefinder")
		}
	}
}

func BenchmarkRouteBFSFrom(b *testing.B) {
	benchSetup(b)
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		base := (i * 65) % len(benchSources)
		for j := 0; j < 65; j++ {
			src := benchSources[(base+j)%len(benchSources)]
			_ = globalRouteFinder.FindShortestPathsFrom(src, maxRangeJumps)
		}
	}
}

func BenchmarkRouteShortestWithThera(b *testing.B) {
	benchSetup(b)
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		for j := 0; j < 32; j++ {
			from := benchSources[(i+j)%len(benchSources)]
			to := benchTargets[(i*7+j*3)%len(benchTargets)]
			_, _ = globalRouteFinder.FindShortestRouteWithThera(from, to, maxRangeJumps)
		}
	}
}

func resetProximityCache() {
	proximityRouteCache.Lock()
	proximityRouteCache.entries = make(map[proximityRouteCacheKey]proximityRouteCacheEntry)
	proximityRouteCache.order = list.New()
	proximityRouteCache.index = make(map[proximityRouteCacheKey]*list.Element)
	proximityRouteCache.fp = ""
	proximityRouteCache.Unlock()
}

func BenchmarkPrecalcRebuild(b *testing.B) {
	benchSetup(b)
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		resetProximityCache()
		rebuildPrecalculatedData(benchKills)
	}
}

func BenchmarkRenderNearTradeHubs(b *testing.B) {
	benchSetup(b)
	resetProximityCache()
	rebuildPrecalculatedData(benchKills)
	result := getNearTradeHubsResult()
	result = mergeHighsecKills(result)
	b.Logf("render set: %d systems", len(result))
	ids := make([]int, 0, 512)
	for _, s := range result {
		for i := 0; i < 3 && i < len(s.RecentKills); i++ {
			for _, a := range s.RecentKills[i].Attackers {
				if a.CharacterID != 0 {
					ids = append(ids, a.CharacterID)
				}
			}
		}
	}
	names, errs := resolveCharacterNames(ids)
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		out := renderHTMLTableWithNames(result, "near_trade_hubs", names, errs, "")
		if len(out) == 0 {
			b.Fatal("empty render")
		}
	}
}
