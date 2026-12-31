package main

import (
	"bufio"
	"encoding/json/v2"
	"os"
	"slices"
	"testing"
)

func TestReplayTmp(t *testing.T) {
	f, err := os.Open(os.Getenv("REPLAY") + "/trace.jsonl")
	if err != nil {
		t.Fatal(err)
	}
	type in struct {
		ID      string  `json:"id"`
		Parent  *string `json:"parent"`
		Order   uint64  `json:"order"`
		At      uint64  `json:"at"`
		Est     *uint64 `json:"est"`
		Waiting bool    `json:"waiting"`
		Res     string  `json:"res"`
	}
	scan := bufio.NewScanner(f)
	scan.Buffer(nil, 64<<20)
	seen, decisions := map[string]int{}, 0
	for scan.Scan() {
		var s struct {
			Variant string   `json:"variant"`
			Jobs    []in     `json:"jobs"`
			Can     []bool   `json:"can"`
			Line    []string `json:"line"`
		}
		if err := json.Unmarshal(scan.Bytes(), &s); err != nil {
			t.Fatal(err)
		}
		var jobs, waiting []*job
		for _, i := range s.Jobs {
			j := &job{ID: i.ID, Parent: i.Parent, Order: i.Order, SubmittedAtMS: i.At, EstimatedMS: i.Est, State: runningState, Resources: []string{"build:" + i.Res}}
			if i.Waiting {
				j.State = waitingState
				waiting = append(waiting, j)
			}
			jobs = append(jobs, j)
		}
		for n, j := range waiting {
			decisions++
			if got := canStart(j, jobs); got != s.Can[n] {
				t.Fatalf("%s 第 %d 份快照：%s 旧 %v 新 %v", s.Variant, seen[s.Variant], j.ID, s.Can[n], got)
			}
		}
		var line []string
		for _, j := range lineUp(slices.Clone(waiting)) {
			line = append(line, j.ID)
		}
		if !slices.Equal(line, s.Line) {
			t.Fatalf("%s 先后不同\n旧 %v\n新 %v", s.Variant, s.Line, line)
		}
		seen[s.Variant]++
	}
	t.Log(seen, decisions)
}
