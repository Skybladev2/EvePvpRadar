// Simple keep-alive HTTP load generator used for the Go-vs-Rust backend comparison.
//go:build ignore

package main

import (
	"flag"
	"fmt"
	"io"
	"net/http"
	"sort"
	"sync"
	"time"
)

func main() {
	url := flag.String("url", "http://127.0.0.1:18080/readyz", "target URL")
	workers := flag.Int("workers", 64, "concurrent workers")
	duration := flag.Duration("duration", 5*time.Second, "measurement duration")
	warmup := flag.Duration("warmup", 1*time.Second, "warmup duration")
	flag.Parse()

	client := &http.Client{
		Transport: &http.Transport{
			MaxIdleConns:        512,
			MaxIdleConnsPerHost: 512,
			MaxConnsPerHost:     512,
			DisableCompression:  false,
		},
		Timeout: 30 * time.Second,
	}

	var wg sync.WaitGroup
	start := make(chan struct{})
	measureStart := time.Now().Add(*warmup)
	deadline := measureStart.Add(*duration)
	latencies := make([][]time.Duration, *workers)
	errCount := 0
	var errMu sync.Mutex

	for w := 0; w < *workers; w++ {
		wg.Add(1)
		go func(w int) {
			defer wg.Done()
			local := make([]time.Duration, 0, 4096)
			<-start
			for time.Now().Before(deadline) {
				t0 := time.Now()
				resp, err := client.Get(*url)
				if err != nil {
					errMu.Lock()
					errCount++
					errMu.Unlock()
					continue
				}
				_, _ = io.Copy(io.Discard, resp.Body)
				resp.Body.Close()
				if resp.StatusCode >= 400 {
					errMu.Lock()
					errCount++
					errMu.Unlock()
					continue
				}
				if t0.After(measureStart) {
					local = append(local, time.Since(t0))
				}
			}
			latencies[w] = local
		}(w)
	}
	time.Sleep(*warmup)
	close(start)
	time.Sleep(*duration)
	wg.Wait()

	var all []time.Duration
	for _, l := range latencies {
		all = append(all, l...)
	}
	sort.Slice(all, func(i, j int) bool { return all[i] < all[j] })
	pct := func(p float64) time.Duration {
		if len(all) == 0 {
			return 0
		}
		i := int(p * float64(len(all)-1))
		return all[i]
	}
	rps := float64(len(all)) / duration.Seconds()
	fmt.Printf("url=%s workers=%d requests=%d errors=%d rps=%.0f p50=%v p95=%v p99=%v max=%v\n",
		*url, *workers, len(all), errCount, rps, pct(0.50), pct(0.95), pct(0.99), pct(1.0))
}
