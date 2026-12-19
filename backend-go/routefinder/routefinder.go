package routefinder

import (
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net/http"
	"os"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"evepvpsearch/doublebuffer"
	"evepvpsearch/logging"
)

// System represents an EVE Online solar system
type System struct {
	SystemID   int        `json:"system_id"`
	SystemName string     `json:"system_name"`
	Stargates  []Stargate `json:"stargates"`
	Security   float64    `json:"security"`
}

// Stargate represents a stargate connection
type Stargate struct {
	ID                    int        `json:"id"`
	Position              [3]float64 `json:"position"`
	DestinationStargateID int        `json:"destination"` // Actually destination system ID
}

const (
	TheraSystemID   = 31000005
	ZarzakhSystemID = 30100000 // Excluded from shortest routes: game mechanics disallow fly-through
)

// ConvertMaxShipSizeEnum converts the API enum value to display text
// API values: small, medium, large, xlarge, capital, unknown (case-insensitive)
func ConvertMaxShipSizeEnum(enumValue string) string {
	enumValue = strings.TrimSpace(strings.ToLower(enumValue))
	switch enumValue {
	case "small":
		return "Destroyer"
	case "medium":
		return "Battlecruiser"
	case "large":
		return "Battleship"
	case "xlarge":
		return "Freighter"
	case "capital":
		return "Capital"
	case "unknown":
		return "Capital" // Default to Capital for unknown to ensure consistency
	default:
		// If empty or invalid, default to Capital
		return "Capital"
	}
}

// maxShipSizeRestrictivenessRank returns a lower number for more restrictive ship sizes.
// Used to pick the most restrictive (minimum) of two wormholes on a route.
func maxShipSizeRestrictivenessRank(displaySize string) int {
	switch displaySize {
	case "Destroyer":
		return 1
	case "Battlecruiser":
		return 2
	case "Battleship":
		return 3
	case "Freighter":
		return 4
	case "Capital":
		return 5
	default:
		return 5 // treat unknown as least restrictive
	}
}

// moreRestrictiveMaxShipSize returns the more restrictive (smaller max ship) of the two.
// Empty string is treated as least restrictive (Capital).
func moreRestrictiveMaxShipSize(a, b string) string {
	if a == "" {
		return b
	}
	if b == "" {
		return a
	}
	ra, rb := maxShipSizeRestrictivenessRank(a), maxShipSizeRestrictivenessRank(b)
	if ra <= rb {
		return a
	}
	return b
}

// TheraSignatureInfo stores information about a Thera wormhole connection.
// Each connection has two signature IDs: one visible in the k-space system
// and one visible in Thera itself.
type TheraSignatureInfo struct {
	SignatureID      string // Signature ID in the k-space system (scan this to enter Thera)
	TheraSignatureID string // Signature ID in Thera (scan this in Thera to exit)
	WhType           string // Kept for backward compatibility, but MaxShipSize is preferred
	MaxShipSize      string // Direct from API: small, medium, large, xlarge, capital, unknown
	IsEOL            bool   // Whether the signature is End-of-Life (EOL)
}

// GraphData contains the graph data structures for double-buffering
type GraphData struct {
	// Adjacency list: systemID -> []destinationSystemID
	Adjacency map[int][]int
	// System name to ID mapping for quick lookup
	SystemNameToID map[string]int
	// System ID to name mapping
	SystemIDToName map[int]string
	// Thera signatures: systemID -> TheraSignatureInfo
	TheraSignatures map[int]TheraSignatureInfo

	// index is a compact, dense representation of Adjacency used by the BFS hot path.
	// It is immutable once published; graph writes rebuild it before swapping buffers.
	index *graphIndex
}

// graphIndex maps system IDs to dense node indexes and stores the adjacency list in
// compressed form. BFS then performs slice indexing instead of map lookups, which is
// the difference between tens of microseconds and a few microseconds per route.
type graphIndex struct {
	systemIDs []int         // dense node index -> system ID
	systemIdx map[int]int32 // system ID -> dense node index
	offsets   []int32       // node -> start in neighbors; len(nodes)+1 entries
	neighbors []int32       // concatenated adjacency lists
}

// copyGraphData creates a deep copy of GraphData
func copyGraphData(src *GraphData) *GraphData {
	dst := &GraphData{
		Adjacency:       make(map[int][]int),
		SystemNameToID:  make(map[string]int),
		SystemIDToName:  make(map[int]string),
		TheraSignatures: make(map[int]TheraSignatureInfo),
		index:           src.index, // immutable; writers replace it after mutating Adjacency
	}

	// Deep copy adjacency map
	for k, v := range src.Adjacency {
		dst.Adjacency[k] = append([]int(nil), v...)
	}

	// Deep copy systemNameToID map
	for k, v := range src.SystemNameToID {
		dst.SystemNameToID[k] = v
	}

	// Deep copy systemIDToName map
	for k, v := range src.SystemIDToName {
		dst.SystemIDToName[k] = v
	}

	// Deep copy theraSignatures map
	for k, v := range src.TheraSignatures {
		dst.TheraSignatures[k] = TheraSignatureInfo{
			SignatureID:      v.SignatureID,
			TheraSignatureID: v.TheraSignatureID,
			WhType:           v.WhType,
			MaxShipSize:      v.MaxShipSize,
			IsEOL:            v.IsEOL,
		}
	}

	return dst
}

// RouteFinder handles local route finding between systems
type RouteFinder struct {
	// Graph data wrapped in double-buffer for lock-free reads
	graphData *doublebuffer.DoubleBuffer[GraphData]

	// Last time Thera signatures were fetched (atomic for rate limiting checks)
	lastTheraFetch atomic.Int64 // Stores unix timestamp in nanoseconds
	// Last time EVE Scout API was called (atomic for rate limiting)
	lastEveScoutRequest atomic.Int64 // Stores unix timestamp in nanoseconds
	// theraFetchMu serialises Thera signature fetches so that concurrent route
	// lookups cannot each start their own request to EVE Scout.
	theraFetchMu sync.Mutex
	// lastTheraAttempt is the last time a fetch was attempted (success OR failure).
	// Used to back off retries while the EVE Scout API is unreachable.
	lastTheraAttempt atomic.Int64 // Stores unix timestamp in nanoseconds

	// HTTP client for API calls (for testing) - rarely changed, no protection needed
	httpClient *http.Client
	// Base URL for Thera API (for testing) - rarely changed, no protection needed
	theraAPIBaseURL string
	// User-Agent sent with HTTP requests
	userAgent string

	// bfsPool reuses BFS scratch buffers across route lookups. Workspaces are only
	// returned when no caller retains their slices (FindShortestRoute does not).
	bfsPool sync.Pool // holds *bfsWorkspace
}

type bfsWorkspace struct {
	visited    []uint32
	parents    []int32
	queue      []int32
	generation uint32
}

// Route represents a path between two systems
type Route struct {
	FromSystemID   int    `json:"from_system_id"`
	ToSystemID     int    `json:"to_system_id"`
	FromSystemName string `json:"from_system_name"`
	ToSystemName   string `json:"to_system_name"`
	Jumps          int    `json:"jumps"`
	Path           []int  `json:"path"` // System IDs in order
	ViaThera       bool   `json:"via_thera,omitempty"`
	TheraInfo      string `json:"thera_info,omitempty"`
	MaxShipSize    string `json:"max_ship_size,omitempty"` // Maximum ship size for Thera route
}

// ShortestPaths stores BFS traversal results from a single source system.
// Distances are measured in jumps; Parents allows path reconstruction.
type ShortestPaths struct {
	Source    int
	Distances map[int]int
	Parents   map[int]int

	// Dense BFS state retained so BuildPath can avoid map lookups.
	index     *graphIndex
	sourceIdx int32
	parentIdx []int32
}

// TheraSignature represents a Thera wormhole signature from EVE Scout API
// Based on actual API response structure from https://api.eve-scout.com/v2/public/signatures
type TheraSignature struct {
	ID             interface{} `json:"id"`                         // Can be string or int
	InSystemID     interface{} `json:"in_system_id,omitempty"`     // System where wormhole is located (source)
	OutSystemID    interface{} `json:"out_system_id,omitempty"`    // System where wormhole leads to (destination)
	InSystemName   string      `json:"in_system_name,omitempty"`   // Name of source system
	OutSystemName  string      `json:"out_system_name,omitempty"`  // Name of destination system
	InSignature    string      `json:"in_signature,omitempty"`     // Signature ID in source system
	OutSignature   string      `json:"out_signature,omitempty"`    // Signature ID in destination system
	SignatureType  string      `json:"signature_type,omitempty"`   // Type of signature (e.g., "wormhole")
	WhType         string      `json:"wh_type,omitempty"`          // Wormhole type (e.g., "N944", "J377")
	MaxShipSize    string      `json:"max_ship_size,omitempty"`    // Max ship size enum: small, medium, large, xlarge, capital, unknown
	MaxShipSizeAlt string      `json:"maxShipSize,omitempty"`      // Alternate camelCase key from API/proxies
	WhExitsOutward bool        `json:"wh_exits_outward,omitempty"` // Direction: true = exits outward from Thera
	Completed      bool        `json:"completed,omitempty"`        // Whether signature is completed
	ExpiresAt      string      `json:"expires_at,omitempty"`       // When signature expires
	EOL            bool        `json:"eol,omitempty"`              // Whether the wormhole is End-of-Life (near collapse)
	EOLAlt         bool        `json:"wh_eol,omitempty"`           // Alternate API field for EOL

	// Legacy fields for backward compatibility
	SystemID      interface{} `json:"system_id,omitempty"`          // Legacy - use InSystemID
	SystemName    string      `json:"system_name,omitempty"`        // Legacy - use InSystemName
	SignatureID   string      `json:"signature_id,omitempty"`       // Legacy - use InSignature
	LeadsTo       string      `json:"leads_to,omitempty"`           // Legacy - use OutSystemName
	LeadsToSystem interface{} `json:"leads_to_system_id,omitempty"` // Legacy - use OutSystemID
}

// EveScoutTheraResponse represents the response from EVE Scout Thera API
type EveScoutTheraResponse struct {
	Signatures []TheraSignature `json:"signatures"`
}

// NewRouteFinder creates a new RouteFinder and initializes it with system data
func NewRouteFinder(systems []System) *RouteFinder {
	initialGraphData := &GraphData{
		Adjacency:       make(map[int][]int),
		SystemNameToID:  make(map[string]int),
		SystemIDToName:  make(map[int]string),
		TheraSignatures: make(map[int]TheraSignatureInfo),
	}

	rf := &RouteFinder{
		graphData:       doublebuffer.NewDoubleBuffer(initialGraphData, copyGraphData),
		httpClient:      &http.Client{Timeout: 10 * time.Second},
		theraAPIBaseURL: "https://api.eve-scout.com",
	}
	// Keep the compact BFS index in sync with every graph mutation, including
	// mutations performed by tests or other callers through graphData.Write.
	rf.graphData.SetWriteHook(rebuildGraphIndex)

	if len(systems) > 0 {
		rf.buildGraph(systems)
	}
	return rf
}

// SetTheraAPIBaseURL sets the base URL for Thera API (for testing)
func (rf *RouteFinder) SetTheraAPIBaseURL(baseURL string) {
	rf.theraAPIBaseURL = baseURL
}

// SetUserAgent sets the User-Agent header sent with HTTP requests
func (rf *RouteFinder) SetUserAgent(ua string) {
	rf.userAgent = ua
}

// SetHTTPClient sets the HTTP client (for testing)
func (rf *RouteFinder) SetHTTPClient(client *http.Client) {
	// No mutex needed - rarely changed and not part of graph data
	rf.httpClient = client
}

// RebuildGraph rebuilds the graph with new system data
func (rf *RouteFinder) RebuildGraph(systems []System) {
	rf.buildGraph(systems)
}

// buildGraph rebuilds the stargate adjacency list from the provided systems.
// Thera wormhole edges are dynamic (EVE Scout data) and are preserved across
// rebuilds so an SDE refresh does not temporarily remove wormhole routes.
func (rf *RouteFinder) buildGraph(systems []System) {
	rf.graphData.Write(func(data *GraphData) {
		preservedThera := data.TheraSignatures
		buildStargateGraph(data, systems)
		applyTheraConnections(data, preservedThera)
	})

	// Read to get count for logging
	readFn := rf.graphData.Read()
	data := readFn()
	log.Printf("RouteFinder: Built graph with %d systems", len(data.Adjacency))
}

// buildStargateGraph resets the graph data and fills it from stargate links.
func buildStargateGraph(data *GraphData, systems []System) {
	data.Adjacency = make(map[int][]int)
	data.SystemNameToID = make(map[string]int)
	data.SystemIDToName = make(map[int]string)
	data.TheraSignatures = make(map[int]TheraSignatureInfo)

	// Build adjacency list and name mappings
	for _, sys := range systems {
		data.SystemIDToName[sys.SystemID] = sys.SystemName
		data.SystemNameToID[sys.SystemName] = sys.SystemID

		// Initialize adjacency list for this system
		if _, ok := data.Adjacency[sys.SystemID]; !ok {
			data.Adjacency[sys.SystemID] = make([]int, 0)
		}

		// Add connections from stargates
		for _, stargate := range sys.Stargates {
			// DestinationStargateID is actually the destination system ID
			destSystemID := stargate.DestinationStargateID
			data.Adjacency[sys.SystemID] = appendUniqueNeighbor(data.Adjacency[sys.SystemID], destSystemID)
		}
	}
}

// applyTheraConnections re-adds previously known Thera wormhole edges and their
// signature metadata after a stargate graph rebuild. Connections to systems that
// no longer exist in the SDE are dropped.
func applyTheraConnections(data *GraphData, signatures map[int]TheraSignatureInfo) {
	if len(signatures) == 0 {
		return
	}
	data.TheraSignatures = make(map[int]TheraSignatureInfo, len(signatures))
	if _, ok := data.Adjacency[TheraSystemID]; !ok {
		data.Adjacency[TheraSystemID] = make([]int, 0)
	}
	for systemID, info := range signatures {
		if _, ok := data.Adjacency[systemID]; !ok {
			continue
		}
		data.TheraSignatures[systemID] = info
		data.Adjacency[systemID] = appendUniqueNeighbor(data.Adjacency[systemID], TheraSystemID)
		data.Adjacency[TheraSystemID] = appendUniqueNeighbor(data.Adjacency[TheraSystemID], systemID)
	}
}

// rebuildGraphIndex recreates the compact BFS representation from Adjacency.
// Graph changes are rare, so the one-off cost is negligible compared with route lookups.
func rebuildGraphIndex(data *GraphData) {
	n := len(data.Adjacency)
	idx := &graphIndex{
		systemIDs: make([]int, 0, n),
		systemIdx: make(map[int]int32, n),
	}
	// Assign every dense node index first so neighbor IDs resolve regardless of map order.
	for systemID := range data.Adjacency {
		idx.systemIdx[systemID] = int32(len(idx.systemIDs))
		idx.systemIDs = append(idx.systemIDs, systemID)
	}
	idx.offsets = make([]int32, n+1)
	neighborCount := 0
	for _, neighbors := range data.Adjacency {
		neighborCount += len(neighbors)
	}
	idx.neighbors = make([]int32, 0, neighborCount)
	for nodeIdx, systemID := range idx.systemIDs {
		idx.offsets[nodeIdx] = int32(len(idx.neighbors))
		for _, neighborID := range data.Adjacency[systemID] {
			neighborIdx, ok := idx.systemIdx[neighborID]
			if !ok {
				continue // destination is not a graph node (should not happen)
			}
			idx.neighbors = append(idx.neighbors, neighborIdx)
		}
	}
	idx.offsets[n] = int32(len(idx.neighbors))
	data.index = idx
}

func appendUniqueNeighbor(neighbors []int, id int) []int {
	for _, existing := range neighbors {
		if existing == id {
			return neighbors
		}
	}
	return append(neighbors, id)
}

// removeNeighbor returns a copy of neighbors with one occurrence of remove omitted.
func removeNeighbor(neighbors []int, remove int) []int {
	if len(neighbors) == 0 {
		return neighbors
	}
	out := neighbors[:0]
	for _, n := range neighbors {
		if n != remove {
			out = append(out, n)
		}
	}
	return out
}

// stripTheraWormholeEdges removes every Thera↔k-space edge from the adjacency graph.
// Thera has no stargates, so any neighbor of Thera was added from EVE Scout data.
// Without this, old wormhole links persist when connections roll and disappear from the API.
func stripTheraWormholeEdges(data *GraphData) {
	old := data.Adjacency[TheraSystemID]
	if len(old) == 0 {
		return
	}
	old = append([]int(nil), old...)
	for _, sysID := range old {
		data.Adjacency[sysID] = removeNeighbor(data.Adjacency[sysID], TheraSystemID)
	}
	data.Adjacency[TheraSystemID] = nil
}

// getBFSWorkspace returns reusable BFS buffers sized for the current graph.
func (rf *RouteFinder) getBFSWorkspace(nodeCount int) *bfsWorkspace {
	if v := rf.bfsPool.Get(); v != nil {
		ws := v.(*bfsWorkspace)
		if len(ws.visited) >= nodeCount {
			ws.generation++
			if ws.generation == 0 {
				for i := range ws.visited {
					ws.visited[i] = 0
				}
				ws.generation = 1
			}
			ws.parents = ws.parents[:nodeCount]
			ws.queue = ws.queue[:0]
			return ws
		}
	}
	return &bfsWorkspace{
		visited:    make([]uint32, nodeCount),
		parents:    make([]int32, nodeCount),
		queue:      make([]int32, 0, 1024),
		generation: 1,
	}
}

func (rf *RouteFinder) putBFSWorkspace(ws *bfsWorkspace) {
	rf.bfsPool.Put(ws)
}

// FindShortestRoute finds the shortest route between two systems using BFS.
// maxJumps limits the search: when > 0, stops exploring paths exceeding this length (returns error if no shorter route).
func (rf *RouteFinder) FindShortestRoute(fromSystemID, toSystemID, maxJumps int) (*Route, error) {
	readFn := rf.graphData.Read()
	data := readFn()

	if fromSystemID == toSystemID {
		return &Route{
			FromSystemID:   fromSystemID,
			ToSystemID:     toSystemID,
			FromSystemName: data.SystemIDToName[fromSystemID],
			ToSystemName:   data.SystemIDToName[toSystemID],
			Jumps:          0,
			Path:           []int{fromSystemID},
		}, nil
	}

	idx := data.index
	if idx == nil {
		return nil, fmt.Errorf("no route found from system %d to system %d", fromSystemID, toSystemID)
	}
	start, ok := idx.systemIdx[fromSystemID]
	if !ok {
		return nil, fmt.Errorf("no route found from system %d to system %d", fromSystemID, toSystemID)
	}
	goal, ok := idx.systemIdx[toSystemID]
	if !ok {
		return nil, fmt.Errorf("no route found from system %d to system %d", fromSystemID, toSystemID)
	}
	zarzakh := int32(-1)
	if z, exists := idx.systemIdx[ZarzakhSystemID]; exists {
		zarzakh = z
	}

	ws := rf.getBFSWorkspace(len(idx.systemIDs))
	defer rf.putBFSWorkspace(ws)
	visited, parents, queue := ws.visited, ws.parents, &ws.queue
	visited[start] = ws.generation
	*queue = append(*queue, start)

	for head, depth := 0, 0; head < len(*queue); depth++ {
		if maxJumps > 0 && depth >= maxJumps {
			break
		}
		levelEnd := len(*queue)
		for ; head < levelEnd; head++ {
			current := (*queue)[head]
			for _, neighbor := range idx.neighbors[idx.offsets[current]:idx.offsets[current+1]] {
				if neighbor == zarzakh || visited[neighbor] == ws.generation {
					continue
				}
				visited[neighbor] = ws.generation
				parents[neighbor] = current
				if neighbor == goal {
					return &Route{
						FromSystemID:   fromSystemID,
						ToSystemID:     toSystemID,
						FromSystemName: data.SystemIDToName[fromSystemID],
						ToSystemName:   data.SystemIDToName[toSystemID],
						Jumps:          depth + 1,
						Path:           buildDensePath(idx, parents, start, goal),
					}, nil
				}
				*queue = append(*queue, neighbor)
			}
		}
	}

	if maxJumps > 0 {
		return nil, fmt.Errorf("no route within %d jumps from system %d to system %d", maxJumps, fromSystemID, toSystemID)
	}
	return nil, fmt.Errorf("no route found from system %d to system %d", fromSystemID, toSystemID)
}

// buildDensePath walks dense parent indexes backwards and returns system IDs.
func buildDensePath(idx *graphIndex, parents []int32, start, goal int32) []int {
	length := 1
	for node := goal; node != start; node = parents[node] {
		length++
	}
	path := make([]int, length)
	node := goal
	for i := length - 1; i >= 0; i-- {
		path[i] = idx.systemIDs[node]
		node = parents[node]
	}
	return path
}

// FindShortestPathsFrom computes shortest-path distances from a source system to all reachable systems.
// maxJumps limits traversal depth when > 0.
func (rf *RouteFinder) FindShortestPathsFrom(fromSystemID, maxJumps int) *ShortestPaths {
	readFn := rf.graphData.Read()
	data := readFn()

	idx := data.index
	if idx == nil {
		return &ShortestPaths{Source: fromSystemID, Distances: map[int]int{}, Parents: map[int]int{}}
	}
	start, ok := idx.systemIdx[fromSystemID]
	if !ok {
		return &ShortestPaths{Source: fromSystemID, Distances: map[int]int{}, Parents: map[int]int{}}
	}
	zarzakh := int32(-1)
	if z, exists := idx.systemIdx[ZarzakhSystemID]; exists {
		zarzakh = z
	}

	nodeCount := len(idx.systemIDs)
	visited := make([]uint32, nodeCount)
	parents := make([]int32, nodeCount)
	distances := make([]int32, nodeCount)
	queue := make([]int32, 0, 1024)
	visited[start] = 1
	queue = append(queue, start)

	for head, depth := 0, 0; head < len(queue); depth++ {
		if maxJumps > 0 && depth >= maxJumps {
			break
		}
		levelEnd := len(queue)
		for ; head < levelEnd; head++ {
			current := queue[head]
			for _, neighbor := range idx.neighbors[idx.offsets[current]:idx.offsets[current+1]] {
				if neighbor == zarzakh || visited[neighbor] != 0 {
					continue
				}
				visited[neighbor] = 1
				parents[neighbor] = current
				distances[neighbor] = int32(depth + 1)
				queue = append(queue, neighbor)
			}
		}
	}

	distMap := make(map[int]int, len(queue))
	parentMap := make(map[int]int, len(queue))
	for _, node := range queue {
		systemID := idx.systemIDs[node]
		distMap[systemID] = int(distances[node])
		if node == start {
			parentMap[systemID] = systemID
		} else {
			parentMap[systemID] = idx.systemIDs[parents[node]]
		}
	}

	return &ShortestPaths{
		Source:    fromSystemID,
		Distances: distMap,
		Parents:   parentMap,
		index:     idx,
		sourceIdx: start,
		parentIdx: parents,
	}
}

// BuildPath reconstructs a route path from the source of ShortestPaths to destination.
// Returns nil if destination is unreachable.
func (rf *RouteFinder) BuildPath(paths *ShortestPaths, toSystemID int) []int {
	if paths == nil {
		return nil
	}
	if _, ok := paths.Distances[toSystemID]; !ok {
		return nil
	}

	if paths.index != nil && paths.parentIdx != nil {
		if goal, ok := paths.index.systemIdx[toSystemID]; ok {
			return buildDensePath(paths.index, paths.parentIdx, paths.sourceIdx, goal)
		}
	}

	rev := make([]int, 0, paths.Distances[toSystemID]+1)
	current := toSystemID
	for {
		rev = append(rev, current)
		parent, ok := paths.Parents[current]
		if !ok {
			return nil
		}
		if current == paths.Source {
			break
		}
		if parent == current {
			break
		}
		current = parent
	}

	path := make([]int, len(rev))
	for i := range rev {
		path[len(rev)-1-i] = rev[i]
	}
	return path
}

const (
	// theraSignaturesTTL is how long a successful Thera signature fetch stays fresh.
	theraSignaturesTTL = 1 * time.Minute
	// theraFetchFailureBackoff is how long to wait after a failed fetch before trying
	// again. Without it a single unavailable EVE Scout API turns every route lookup into
	// another 10s request, so one page render (dozens of lookups) blocks for minutes.
	theraFetchFailureBackoff = 30 * time.Second
)

// theraRefreshNeeded reports whether the cached Thera signatures should be refreshed now:
// they are stale and we are not inside the post-failure backoff window.
func (rf *RouteFinder) theraRefreshNeeded() bool {
	now := time.Now()
	if last := rf.lastTheraAttempt.Load(); last != 0 && now.Sub(time.Unix(0, last)) < theraFetchFailureBackoff {
		return false // a recent attempt failed; back off
	}
	if last := rf.lastTheraFetch.Load(); last != 0 && now.Sub(time.Unix(0, last)) < theraSignaturesTTL {
		return false // cache is fresh
	}
	return true
}

// triggerTheraRefresh schedules a background Thera refresh when the cache is stale.
// It never blocks the caller, so request paths stay responsive when EVE Scout is slow
// or unreachable. Concurrent callers are collapsed by the single-flight fetch lock.
func (rf *RouteFinder) triggerTheraRefresh() {
	if os.Getenv("KILL_CORPUS") != "" {
		return
	}
	if !rf.theraRefreshNeeded() {
		return
	}
	go rf.fetchTheraSignaturesInternal(false)
}

// EnsureTheraSignaturesFresh refreshes Thera signatures in the background when the
// cache is stale. The call returns immediately; callers use the data currently loaded.
func (rf *RouteFinder) EnsureTheraSignaturesFresh() {
	rf.triggerTheraRefresh()
}

// FindShortestRouteWithThera finds the shortest route, considering Thera wormholes.
// maxJumps limits the search (0 = unlimited).
func (rf *RouteFinder) FindShortestRouteWithThera(fromSystemID, toSystemID, maxJumps int) (*Route, error) {
	// Refresh Thera signatures in the background if needed; never block the request on
	// the EVE Scout API. Route finding uses whatever signatures are currently loaded.
	rf.triggerTheraRefresh()

	// Try direct route first
	directRoute, directErr := rf.FindShortestRoute(fromSystemID, toSystemID, maxJumps)

	// Try routes through Thera
	theraSystemID := TheraSystemID
	theraRoutes := make([]*Route, 0)

	// Check if we can reach Thera from source
	routeToThera, errToThera := rf.FindShortestRoute(fromSystemID, theraSystemID, maxJumps)
	if errToThera == nil {
		// Check if we can reach destination from Thera
		routeFromThera, errFromThera := rf.FindShortestRoute(theraSystemID, toSystemID, maxJumps)
		if errFromThera == nil {
			// Combine routes (avoid duplicate Thera in path)
			combinedPath := make([]int, 0, len(routeToThera.Path)+len(routeFromThera.Path)-1)
			combinedPath = append(combinedPath, routeToThera.Path...)
			combinedPath = append(combinedPath, routeFromThera.Path[1:]...) // Skip first element (Thera) to avoid duplicate

			readFn := rf.graphData.Read()
			data := readFn()

			// Determine max ship size from BOTH wormholes on the route: inbound (system before Thera)
			// and outbound (system after Thera). Use the more restrictive of the two, since you must
			// fit through both to complete the route. E.g. route LanseZ -> Thera -> O-ZXUV: inbound
			// is LanseZ (Medium), outbound is O-ZXUV (maybe Freighter) -> show Medium.
			var afterTheraSize, beforeTheraSize string

			// System AFTER Thera (outbound wormhole from Thera)
			for i := 1; i < len(combinedPath); i++ {
				if combinedPath[i-1] == theraSystemID {
					systemID := combinedPath[i]
					if sigInfo, exists := data.TheraSignatures[systemID]; exists {
						if sigInfo.MaxShipSize != "" {
							afterTheraSize = sigInfo.MaxShipSize
						} else {
							afterTheraSize = "Capital"
						}
					}
					break
				}
			}
			// System BEFORE Thera (inbound wormhole into Thera)
			for i := 0; i < len(combinedPath)-1; i++ {
				if combinedPath[i+1] == theraSystemID {
					systemID := combinedPath[i]
					if sigInfo, exists := data.TheraSignatures[systemID]; exists {
						if sigInfo.MaxShipSize != "" {
							beforeTheraSize = sigInfo.MaxShipSize
						} else {
							beforeTheraSize = "Capital"
						}
					}
					break
				}
			}
			maxShipSize := moreRestrictiveMaxShipSize(beforeTheraSize, afterTheraSize)
			if maxShipSize == "" {
				maxShipSize = "Capital"
			}

			combinedJumps := len(combinedPath) - 1
			// When maxJumps is set, only add Thera route if it's within limit
			if maxJumps <= 0 || combinedJumps <= maxJumps {
				theraRoute := &Route{
					FromSystemID:   fromSystemID,
					ToSystemID:     toSystemID,
					FromSystemName: data.SystemIDToName[fromSystemID],
					ToSystemName:   data.SystemIDToName[toSystemID],
					Jumps:          combinedJumps,
					Path:           combinedPath,
					ViaThera:       true,
					TheraInfo:      "Route via Thera",
					MaxShipSize:    maxShipSize,
				}
				theraRoutes = append(theraRoutes, theraRoute)
			}
		}
	}

	// Return shortest route
	if directErr != nil && len(theraRoutes) == 0 {
		return nil, directErr
	}

	if directErr != nil {
		return theraRoutes[0], nil
	}

	if len(theraRoutes) == 0 {
		return directRoute, nil
	}

	// Compare direct route with Thera route
	if directRoute.Jumps <= theraRoutes[0].Jumps {
		return directRoute, nil
	}

	return theraRoutes[0], nil
}

// fetchTheraSignatures fetches Thera signatures from the EVE Scout API when the cache is
// stale. Concurrent fetches are collapsed by theraFetchMu; a failed fetch is backed off so
// callers do not hammer the API.
func (rf *RouteFinder) fetchTheraSignatures() {
	rf.fetchTheraSignaturesInternal(false)
}

// fetchTheraSignaturesInternal performs the actual fetch. When force is false the fetch is
// skipped if the cache is fresh or we are inside the post-failure backoff window.
func (rf *RouteFinder) fetchTheraSignaturesInternal(force bool) {
	// Single-flight: if a fetch is already running, use the data we already have.
	if !rf.theraFetchMu.TryLock() {
		return
	}
	defer rf.theraFetchMu.Unlock()

	if !force && !rf.theraRefreshNeeded() {
		return
	}
	// Record the attempt up front so a failure backs off every caller, not just this one.
	rf.lastTheraAttempt.Store(time.Now().UnixNano())

	// Read values needed for HTTP request (not protected by mutex - rarely changed)
	url := rf.theraAPIBaseURL + "/v2/public/signatures"
	client := rf.httpClient

	if client == nil {
		client = &http.Client{Timeout: 10 * time.Second}
	}

	req, err := http.NewRequest("GET", url, nil)
	if err != nil {
		log.Printf("Error creating request for Thera signatures: %v", err)
		return
	}
	if rf.userAgent != "" {
		req.Header.Set("User-Agent", rf.userAgent)
		req.Header.Set("X-User-Agent", rf.userAgent)
	}
	resp, err := client.Do(req)
	if err != nil {
		log.Printf("Error fetching Thera signatures: %v", err)
		return
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		log.Printf("EVE Scout API returned status code: %d for Thera signatures", resp.StatusCode)
		return
	}

	bodyBytes, err := io.ReadAll(resp.Body)
	if err != nil {
		log.Printf("Error reading Thera signatures response: %v", err)
		return
	}

	// First, parse as raw JSON to inspect the actual structure and field names (debug only)
	var rawArray []map[string]interface{}
	if err := json.Unmarshal(bodyBytes, &rawArray); err == nil && len(rawArray) > 0 {
		firstSig := rawArray[0]
		logging.Debugf("RouteFinder: API response structure - available fields: %v", getMapKeys(firstSig))
		if systemIDVal, ok := firstSig["system_id"]; ok {
			logging.Debugf("RouteFinder: system_id example: %v (type: %T)", systemIDVal, systemIDVal)
		} else {
			logging.Debugf("RouteFinder: WARNING - system_id field not found in API response!")
		}
		if leadsToVal, ok := firstSig["leads_to_system_id"]; ok {
			logging.Debugf("RouteFinder: leads_to_system_id example: %v (type: %T)", leadsToVal, leadsToVal)
		} else {
			logging.Debugf("RouteFinder: leads_to_system_id field not found - checking alternatives...")
			for _, key := range []string{"leadsToSystemId", "leads_to", "destination_system_id", "destinationSystemId"} {
				if val, ok := firstSig[key]; ok {
					logging.Debugf("RouteFinder: Found alternative field '%s': %v (type: %T)", key, val, val)
				}
			}
		}
		if whTypeVal, ok := firstSig["wh_type"]; ok {
			logging.Debugf("RouteFinder: wh_type example: %v", whTypeVal)
		}
	}

	// Now try to parse into our struct
	var allSignatures []TheraSignature
	var theraResponse EveScoutTheraResponse

	// First, try parsing as an array directly
	if err := json.Unmarshal(bodyBytes, &allSignatures); err != nil {
		// If that fails, try parsing as an object with a signatures field
		if err2 := json.Unmarshal(bodyBytes, &theraResponse); err2 != nil {
			log.Printf("Error parsing Thera signatures (tried array and object formats): %v, %v", err, err2)
			maxLen := 500
			if len(bodyBytes) < maxLen {
				maxLen = len(bodyBytes)
			}
			log.Printf("Response body (first %d chars): %s", maxLen, string(bodyBytes[:maxLen]))
			return
		}
		allSignatures = theraResponse.Signatures
	}

	logging.Debugf("RouteFinder: Parsed %d total signatures from API", len(allSignatures))

	// Filter for Thera signatures only
	// The API returns all signatures. We need to filter for ones that connect to Thera (31000005)
	// API uses: in_system_id (where wormhole is) and out_system_id (where it leads to)
	theraSignatures := make([]TheraSignature, 0)
	for i, sig := range allSignatures {
		// Get system IDs - API uses in_system_id and out_system_id
		inSystemID := getIntFromInterface(sig.InSystemID)
		if inSystemID == 0 {
			// Fallback to legacy field
			inSystemID = getIntFromInterface(sig.SystemID)
		}
		outSystemID := getIntFromInterface(sig.OutSystemID)
		if outSystemID == 0 {
			// Fallback to legacy field
			outSystemID = getIntFromInterface(sig.LeadsToSystem)
		}

		if i < 3 {
			logging.Debugf("RouteFinder: Signature %d - in_system_id=%v, out_system_id=%v, in_system_name=%s, out_system_name=%s, wh_type=%s, wh_exits_outward=%v, completed=%v",
				i, inSystemID, outSystemID, sig.InSystemName, sig.OutSystemName, sig.WhType, sig.WhExitsOutward, sig.Completed)
		}

		// Check if this signature connects to Thera:
		// 1. out_system_id = 31000005 (wormhole leads TO Thera)
		// 2. in_system_id = 31000005 (wormhole is IN Thera, leads outward)
		// 3. out_system_name = "Thera" (text match)
		// 4. in_system_name = "Thera" (signature is in Thera)
		isTheraConnection := outSystemID == TheraSystemID ||
			inSystemID == TheraSystemID ||
			sig.OutSystemName == "Thera" ||
			sig.InSystemName == "Thera"

		if isTheraConnection && (inSystemID > 0 || outSystemID > 0) {
			theraSignatures = append(theraSignatures, sig)
		}
	}

	logging.Debugf("RouteFinder: Filtered to %d Thera signatures from %d total", len(theraSignatures), len(allSignatures))

	// Use the filtered list
	theraResponse = EveScoutTheraResponse{Signatures: theraSignatures}

	// Update Thera signatures and adjacency maps using double-buffer Write
	rf.graphData.Write(func(data *GraphData) {
		stripTheraWormholeEdges(data)
		data.TheraSignatures = make(map[int]TheraSignatureInfo)
		for _, sig := range theraResponse.Signatures {
			// Get system IDs from API response
			inSystemID := getIntFromInterface(sig.InSystemID)
			if inSystemID == 0 {
				inSystemID = getIntFromInterface(sig.SystemID) // Fallback to legacy
			}
			outSystemID := getIntFromInterface(sig.OutSystemID)
			if outSystemID == 0 {
				outSystemID = getIntFromInterface(sig.LeadsToSystem) // Fallback to legacy
			}

			// Extract both signature IDs from the API response.
			// - WH in k-space leading TO Thera: InSignature is k-space side, OutSignature is Thera side.
			// - WH in Thera leading outward: InSignature is Thera side, OutSignature is k-space side.
			// The API can report the same connection from either (or both) directions,
			// so we store both and merge when the other direction also exists.
			kspaceSig := strings.TrimSpace(sig.InSignature)
			theraSig := strings.TrimSpace(sig.OutSignature)
			if inSystemID == TheraSystemID {
				// WH scanned in Thera, leads outward to k-space
				kspaceSig, theraSig = theraSig, kspaceSig
			}
			// Fallback: try legacy fields
			if kspaceSig == "" {
				kspaceSig = strings.TrimSpace(sig.SignatureID)
			}
			if kspaceSig == "" {
				kspaceSig = getStringFromInterface(sig.ID)
			}

			// Determine which system connects to Thera
			// If out_system_id == Thera, then in_system_id connects to Thera
			// If in_system_id == Thera, then out_system_id connects to Thera
			var systemConnectingToThera int
			if outSystemID == TheraSystemID {
				systemConnectingToThera = inSystemID
			} else if inSystemID == TheraSystemID {
				systemConnectingToThera = outSystemID
			} else {
				// Should not happen if filtering worked correctly
				log.Printf("Warning: Thera signature has neither in_system_id nor out_system_id equal to Thera: in=%v, out=%v", inSystemID, outSystemID)
				continue
			}

			if systemConnectingToThera == 0 {
				log.Printf("Warning: Invalid system ID in Thera signature: in_system_id=%v, out_system_id=%v", inSystemID, outSystemID)
				continue
			}

			// Store signature mapping with WhType and MaxShipSize
			// Prefer MaxShipSize from API (snake_case or camelCase), fallback to Capital if not available
			rawSize := strings.TrimSpace(sig.MaxShipSize)
			if rawSize == "" {
				rawSize = strings.TrimSpace(sig.MaxShipSizeAlt)
			}
			var maxShipSize string
			if rawSize == "" {
				maxShipSize = "Capital"
			} else {
				maxShipSize = ConvertMaxShipSizeEnum(rawSize)
			}

			// EOL: use API eol/wh_eol if present, or derive from expires_at (< 4h left)
			isEOL := sig.EOL || sig.EOLAlt || isEOLFromExpiresAt(sig.ExpiresAt)

			// Merge with existing entry — the API can report the same wormhole
			// from both directions (scanned in Thera and scanned in k-space).
			// Each direction provides half the picture, so we merge them.
			if existing, ok := data.TheraSignatures[systemConnectingToThera]; ok {
				if existing.SignatureID == "" {
					existing.SignatureID = kspaceSig
				}
				if existing.TheraSignatureID == "" {
					existing.TheraSignatureID = theraSig
				}
				if whType := strings.TrimSpace(sig.WhType); whType != "" {
					existing.WhType = whType
				}
				if existing.MaxShipSize == "" || existing.MaxShipSize == "Capital" {
					existing.MaxShipSize = maxShipSize
				}
				existing.IsEOL = existing.IsEOL || isEOL
				data.TheraSignatures[systemConnectingToThera] = existing
			} else {
				data.TheraSignatures[systemConnectingToThera] = TheraSignatureInfo{
					SignatureID:      kspaceSig,
					TheraSignatureID: theraSig,
					WhType:           strings.TrimSpace(sig.WhType),
					MaxShipSize:      maxShipSize,
					IsEOL:            isEOL,
				}
			}

			// Add bidirectional Thera connections to adjacency list
			// Thera (31000005) <-> systemConnectingToThera
			if _, exists := data.Adjacency[TheraSystemID]; !exists {
				data.Adjacency[TheraSystemID] = make([]int, 0)
			}
			// Check if connection already exists
			found := false
			for _, existing := range data.Adjacency[TheraSystemID] {
				if existing == systemConnectingToThera {
					found = true
					break
				}
			}
			if !found {
				data.Adjacency[TheraSystemID] = append(data.Adjacency[TheraSystemID], systemConnectingToThera)
			}

			// Add reverse connection (from systemConnectingToThera to Thera)
			if _, exists := data.Adjacency[systemConnectingToThera]; !exists {
				data.Adjacency[systemConnectingToThera] = make([]int, 0)
			}
			found = false
			for _, existing := range data.Adjacency[systemConnectingToThera] {
				if existing == TheraSystemID {
					found = true
					break
				}
			}
			if !found {
				data.Adjacency[systemConnectingToThera] = append(data.Adjacency[systemConnectingToThera], TheraSystemID)
			}
		}
	})

	// Update timestamp atomically after successful update
	rf.lastTheraFetch.Store(time.Now().UnixNano())

	readFn := rf.graphData.Read()
	data := readFn()
	logging.Debugf("RouteFinder: Updated Thera signatures, %d active connections", len(data.TheraSignatures))
}

// eolExpiryThreshold is the time left below which a Thera signature is considered EOL
const eolExpiryThreshold = 4 * time.Hour

// isEOLFromExpiresAt returns true if expires_at is set and the signature expires in less than 4 hours.
// EVE Scout API: expires_at* string - "The time when the signature will expire."
func isEOLFromExpiresAt(expiresAt string) bool {
	expiresAt = strings.TrimSpace(expiresAt)
	if expiresAt == "" {
		return false
	}
	// Try common ISO8601/RFC3339 formats
	layouts := []string{
		time.RFC3339,
		"2006-01-02T15:04:05Z",
		"2006-01-02T15:04:05.999Z",
		"2006-01-02 15:04:05",
	}
	var t time.Time
	var err error
	for _, layout := range layouts {
		t, err = time.Parse(layout, expiresAt)
		if err == nil {
			break
		}
	}
	if err != nil {
		log.Printf("RouteFinder: could not parse expires_at %q: %v", expiresAt, err)
		return false
	}
	remaining := time.Until(t)
	return remaining > 0 && remaining < eolExpiryThreshold
}

// Helper functions to handle API response fields that might be strings or ints
func getIntFromInterface(val interface{}) int {
	if val == nil {
		return 0
	}
	switch v := val.(type) {
	case int:
		return v
	case int64:
		return int(v)
	case float64:
		return int(v)
	case string:
		if i, err := strconv.Atoi(v); err == nil {
			return i
		}
		return 0
	default:
		return 0
	}
}

func getStringFromInterface(val interface{}) string {
	if val == nil {
		return ""
	}
	switch v := val.(type) {
	case string:
		return v
	case int:
		return strconv.Itoa(v)
	case int64:
		return strconv.FormatInt(v, 10)
	case float64:
		return strconv.FormatFloat(v, 'f', -1, 64)
	default:
		return fmt.Sprintf("%v", v)
	}
}

// getMapKeys returns keys of a map for debugging
func getMapKeys(m map[string]interface{}) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	return keys
}

// GetTheraSignaturesCount returns the number of active Thera signatures
func (rf *RouteFinder) GetTheraSignaturesCount() int {
	readFn := rf.graphData.Read()
	data := readFn()
	return len(data.TheraSignatures)
}

// GetTheraSignaturesFingerprint returns a stable string that changes when any Thera
// connection or signature id changes (including swaps that keep the same count).
func (rf *RouteFinder) GetTheraSignaturesFingerprint() string {
	readFn := rf.graphData.Read()
	data := readFn()
	if len(data.TheraSignatures) == 0 {
		return ""
	}
	ids := make([]int, 0, len(data.TheraSignatures))
	for id := range data.TheraSignatures {
		ids = append(ids, id)
	}
	sort.Ints(ids)
	var b strings.Builder
	for i, id := range ids {
		if i > 0 {
			b.WriteByte('|')
		}
		info := data.TheraSignatures[id]
		fmt.Fprintf(&b, "%d:%s", id, info.SignatureID)
	}
	return b.String()
}

// GetTheraSignatureInfoForRoute returns MaxShipSize and EOL flag for a route that goes through Thera.
// Uses the more restrictive of inbound (system before Thera) and outbound (system after Thera) wormholes.
func (rf *RouteFinder) GetTheraSignatureInfoForRoute(path []int) (string, bool) {
	readFn := rf.graphData.Read()
	data := readFn()

	var afterTheraSize, beforeTheraSize string
	var eol bool

	for i := 1; i < len(path); i++ {
		if path[i-1] == TheraSystemID {
			systemID := path[i]
			if sigInfo, exists := data.TheraSignatures[systemID]; exists {
				if sigInfo.MaxShipSize != "" {
					afterTheraSize = sigInfo.MaxShipSize
				} else {
					afterTheraSize = "Capital"
				}
				eol = eol || sigInfo.IsEOL
			}
			break
		}
	}
	for i := 0; i < len(path)-1; i++ {
		if path[i+1] == TheraSystemID {
			systemID := path[i]
			if sigInfo, exists := data.TheraSignatures[systemID]; exists {
				if sigInfo.MaxShipSize != "" {
					beforeTheraSize = sigInfo.MaxShipSize
				} else {
					beforeTheraSize = "Capital"
				}
				eol = eol || sigInfo.IsEOL
			}
			break
		}
	}
	maxShipSize := moreRestrictiveMaxShipSize(beforeTheraSize, afterTheraSize)
	if maxShipSize == "" {
		return "", false
	}
	return maxShipSize, eol
}

// GetTheraSignatureIDsForRoute returns signature IDs for inbound and outbound Thera wormholes
// used by the provided route path.
//
// - inboundSig: signature ID in the system right BEFORE Thera that leads into Thera
// - outboundSig: signature ID in Thera itself that leads to the system right AFTER Thera
//
// eol is true if either signature is marked as End-of-Life.
func (rf *RouteFinder) GetTheraSignatureIDsForRoute(path []int) (inboundSig, outboundSig string, eol bool) {
	readFn := rf.graphData.Read()
	data := readFn()

	// Outbound: Thera -> X (user is in Thera, needs the Thera-side signature)
	for i := 1; i < len(path); i++ {
		if path[i-1] == TheraSystemID {
			systemID := path[i]
			if sigInfo, exists := data.TheraSignatures[systemID]; exists {
				outboundSig = sigInfo.TheraSignatureID
				if outboundSig == "" {
					outboundSig = sigInfo.SignatureID
				}
				eol = eol || sigInfo.IsEOL
			}
			break
		}
	}

	// Inbound: X -> Thera (user is in X, needs the k-space-side signature)
	for i := 0; i < len(path)-1; i++ {
		if path[i+1] == TheraSystemID {
			systemID := path[i]
			if sigInfo, exists := data.TheraSignatures[systemID]; exists {
				inboundSig = sigInfo.SignatureID
				eol = eol || sigInfo.IsEOL
			}
			break
		}
	}

	return inboundSig, outboundSig, eol
}

// ForceFetchTheraSignatures forces a fetch of Thera signatures, bypassing the freshness
// check (used by the periodic update listener). Still single-flight and context-bounded.
func (rf *RouteFinder) ForceFetchTheraSignatures() {
	rf.fetchTheraSignaturesInternal(true)
}

// SetMockTheraSignaturesWithWhType sets mock Thera signatures with WhType information
// signatures is a map of systemID -> signature name
// whTypes is an optional map of systemID -> WhType (if nil, defaults will be used)
// eolSystems is an optional map of systemID -> true for signatures that should be End-of-Life in mock data
func (rf *RouteFinder) SetMockTheraSignaturesWithWhType(signatures map[int]string, whTypes map[int]string, eolSystems map[int]bool) {
	rf.graphData.Write(func(data *GraphData) {
		stripTheraWormholeEdges(data)
		// Clear existing Thera signatures
		data.TheraSignatures = make(map[int]TheraSignatureInfo)

		// Add mock signatures with WhType
		for systemID, sigName := range signatures {
			whType := ""
			if whTypes != nil {
				if wt, exists := whTypes[systemID]; exists {
					whType = wt
				}
			}
			// If no WhType provided, use a default for testing (Capital class wormhole)
			if whType == "" {
				whType = "N944" // Default to Capital class for mock data
			}
			// Convert WhType to MaxShipSize for mock data (default to Capital)
			maxShipSize := "Capital"

			// Mark selected mock signatures as End-of-Life so EOL is visible in UI
			isEOL := false
			if eolSystems != nil {
				if flag, exists := eolSystems[systemID]; exists && flag {
					isEOL = true
				}
			}
			data.TheraSignatures[systemID] = TheraSignatureInfo{
				SignatureID:      sigName,
				TheraSignatureID: sigName,
				WhType:           whType,
				MaxShipSize:      maxShipSize,
				IsEOL:            isEOL,
			}

			// Add bidirectional Thera connections to adjacency list
			theraSystemID := TheraSystemID

			// Add connection from Thera to system
			if _, exists := data.Adjacency[theraSystemID]; !exists {
				data.Adjacency[theraSystemID] = make([]int, 0)
			}
			found := false
			for _, existing := range data.Adjacency[theraSystemID] {
				if existing == systemID {
					found = true
					break
				}
			}
			if !found {
				data.Adjacency[theraSystemID] = append(data.Adjacency[theraSystemID], systemID)
			}

			// Add reverse connection (from system to Thera)
			if _, exists := data.Adjacency[systemID]; !exists {
				data.Adjacency[systemID] = make([]int, 0)
			}
			found = false
			for _, existing := range data.Adjacency[systemID] {
				if existing == theraSystemID {
					found = true
					break
				}
			}
			if !found {
				data.Adjacency[systemID] = append(data.Adjacency[systemID], theraSystemID)
			}
		}
	})

	// Update timestamp to indicate signatures are loaded
	rf.lastTheraFetch.Store(time.Now().UnixNano())

	// Read to get count for logging
	readFn := rf.graphData.Read()
	data := readFn()
	log.Printf("RouteFinder: Set %d mock Thera signatures", len(data.TheraSignatures))
}

// SetMockZarzakhConnections sets mock Zarzakh connections for development mode
// systemIDs is a list of system IDs that should connect to Zarzakh (30100000)
func (rf *RouteFinder) SetMockZarzakhConnections(systemIDs []int) {
	rf.graphData.Write(func(data *GraphData) {
		// Ensure Zarzakh system exists in the graph
		if _, exists := data.Adjacency[ZarzakhSystemID]; !exists {
			data.Adjacency[ZarzakhSystemID] = make([]int, 0)
		}
		if _, exists := data.SystemIDToName[ZarzakhSystemID]; !exists {
			data.SystemIDToName[ZarzakhSystemID] = "Zarzakh"
			data.SystemNameToID["Zarzakh"] = ZarzakhSystemID
		}

		// Add bidirectional Zarzakh connections
		for _, systemID := range systemIDs {
			// Add connection from Zarzakh to system
			found := false
			for _, existing := range data.Adjacency[ZarzakhSystemID] {
				if existing == systemID {
					found = true
					break
				}
			}
			if !found {
				data.Adjacency[ZarzakhSystemID] = append(data.Adjacency[ZarzakhSystemID], systemID)
			}

			// Add reverse connection (from system to Zarzakh)
			if _, exists := data.Adjacency[systemID]; !exists {
				data.Adjacency[systemID] = make([]int, 0)
			}
			found = false
			for _, existing := range data.Adjacency[systemID] {
				if existing == ZarzakhSystemID {
					found = true
					break
				}
			}
			if !found {
				data.Adjacency[systemID] = append(data.Adjacency[systemID], ZarzakhSystemID)
			}
		}
	})

	log.Printf("RouteFinder: Set %d mock Zarzakh connections", len(systemIDs))
}
