package main

import (
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func repo(t *testing.T) *kit.Git {
	t.Helper()
	dir := t.TempDir()
	if _, err := kit.GitAt(dir, "init", nil, nil, "init", "-q"); err != nil {
		t.Fatal(err)
	}
	g, err := kit.DiscoverLocal(dir)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = kit.GitAt(dir, "commit", nil, nil, "-c", "user.name=test", "-c", "user.email=test@example.org", "commit", "--allow-empty", "-qm", "test"); err != nil {
		t.Fatal(err)
	}
	return g
}

func collect(t *testing.T, g *kit.Git, at string, values ...float64) sample {
	t.Helper()
	in := input{Object: "follow", Scene: "warm", At: at, Metrics: map[string]metric{"cpu": {Unit: "s", Values: values}}}
	if at == "2027-01-01T12:00:00Z" {
		in.Goal = "减少等待"
		in.Conditions = map[string]string{"files": "3000"}
		in.Docs = []document{{Path: "plan.md", Section: "warm"}}
	}
	s, err := record(g, in)
	if err != nil {
		t.Fatal(err)
	}
	return s
}

func TestHistory(t *testing.T) {
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	t.Setenv("HOME", t.TempDir())
	t.Setenv("AppData", t.TempDir())
	g := repo(t)
	first := collect(t, g, "2027-01-01T12:00:00Z", 5, 9, 7)
	last := collect(t, g, "2027-01-03T12:00:00Z", 2, 4)
	mid := collect(t, g, "2027-01-02T12:00:00+08:00", 6)
	if mid.Version != first.Version || mid.Scenario.Docs[0].Commit != first.Commit {
		t.Fatal("场景丢失")
	}
	out, _, err := compare(database(g), []string{last.ID})
	if err != nil {
		t.Fatal(err)
	}
	c := out["changes"].(map[string]change)["cpu"]
	if c.Before != 6 || c.After != 3 || *c.Percent != -50 {
		t.Fatal(c)
	}
	other := repo(t)
	collect(t, other, "2027-01-01T12:00:00Z", 1)
	items, err := (filter{all: true, doc: "plan.md", since: "2027-01-01T12:00:00Z", limit: 3}).history("")
	if err != nil || len(items) != 3 || items[0].ID != last.ID || items[1].ID != mid.ID {
		t.Fatal(items, err)
	}
	items, err = (filter{all: true, doc: "plan.md"}).history("")
	if err != nil || len(items) != 4 {
		t.Fatal(items, err)
	}
}

func TestExchange(t *testing.T) {
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	t.Setenv("HOME", t.TempDir())
	t.Setenv("AppData", t.TempDir())
	a, b := repo(t), repo(t)
	collect(t, a, "2027-01-01T12:00:00Z", 5)
	collect(t, b, "2027-01-01T12:00:00Z", 6)
	refresh := request{Protocol: 1, Op: "refresh"}
	if _, err := exchange(a, refresh); err != nil {
		t.Fatal(err)
	}
	oid, err := a.ReadRef(ref)
	if err != nil {
		t.Fatal(err)
	}
	blobs, err := a.Objects([]string{*oid})
	if err != nil {
		t.Fatal(err)
	}
	if _, err = b.WriteBlob(blobs[0]); err != nil {
		t.Fatal(err)
	}
	for range 2 {
		reply, err := exchange(b, request{Protocol: 1, Op: "receive", Sources: map[string]string{"a": *oid}})
		if err != nil || reply["result"].(map[string]any)["peer_errors"] != nil {
			t.Fatal(reply, err)
		}
	}
	items, err := query(database(b), "ORDER BY seq")
	if err != nil || len(items) != 2 || items[0].Received != nil || items[1].Received == nil {
		t.Fatal(items, err)
	}
	if _, err = exchange(b, refresh); err != nil {
		t.Fatal(err)
	}
	target, err := b.ReadRef(ref)
	if err != nil {
		t.Fatal(err)
	}
	data, err := b.Objects([]string{*target})
	if err != nil {
		t.Fatal(err)
	}
	var sent bundle
	if err = kit.Decode(data[0], &sent); err != nil || len(sent.Samples) != 1 || sent.Samples[0].ID != items[0].ID {
		t.Fatal(sent, err)
	}
}

func TestBadRecord(t *testing.T) {
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	t.Setenv("HOME", t.TempDir())
	t.Setenv("AppData", t.TempDir())
	g := repo(t)
	_, err := record(g, input{Object: "follow", Scene: "warm", Goal: "耗时", Metrics: map[string]metric{"cpu": {Unit: "s"}}})
	if !kit.IsCode(err, "metric") {
		t.Fatal(err)
	}
	items, err := query(database(g), "")
	if err != nil || len(items) != 0 {
		t.Fatal(items, err)
	}
}

func TestWorktreeAndScenarioChanges(t *testing.T) {
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	t.Setenv("HOME", t.TempDir())
	t.Setenv("AppData", t.TempDir())
	g := repo(t)
	dir := t.TempDir()
	if _, err := g.Run(nil, "worktree", "add", "--detach", dir); err != nil {
		t.Fatal(err)
	}
	if _, err := kit.GitAt(dir, "commit", nil, nil, "-c", "user.name=test", "-c", "user.email=test@example.org", "commit", "--allow-empty", "-qm", "worktree"); err != nil {
		t.Fatal(err)
	}
	linked, err := kit.DiscoverLocal(dir)
	if err != nil {
		t.Fatal(err)
	}
	first := collect(t, g, "2027-01-01T12:00:00Z", 1)
	second := collect(t, linked, "2027-01-02T12:00:00Z", 2)
	if first.Commit == second.Commit || first.Version != second.Version || database(g) != database(linked) {
		t.Fatal(first, second)
	}
	third, err := record(linked, input{Object: "follow", Scene: "warm", Goal: "新目标", At: "2027-01-03T12:00:00Z", Metrics: map[string]metric{"cpu": {Unit: "ms", Values: []float64{2}}}})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err = compare(database(g), []string{third.ID}); !kit.IsCode(err, "missing") {
		t.Fatal(err)
	}
	out, _, err := compare(database(g), []string{first.ID, third.ID})
	if err != nil || out["skipped"].(map[string]string)["cpu"] != "unit_mismatch" || len(out["differences"].([]string)) != 1 {
		t.Fatal(out, err)
	}
}
