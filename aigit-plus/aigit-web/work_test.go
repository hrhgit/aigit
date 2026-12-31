package main

import (
	"os"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 和 site 逐字段核对同一组输入、输出，含 null 和空数组的区别。
func TestWorkSamples(t *testing.T) {
	data, err := os.ReadFile("../aigit-web-kit/samples/work.json")
	if err != nil {
		t.Fatal(err)
	}
	var samples []object
	if err := kit.Decode(data, &samples); err != nil {
		t.Fatal(err)
	}
	for _, sample := range samples {
		t.Run(str(sample["name"]), func(t *testing.T) {
			in := sampleInput(obj(sample["input"]))
			got, want := encode(in.build()), encode(sample["expected"])
			if got != want {
				i := 0
				for i < min(len(got), len(want)) && got[i] == want[i] {
					i++
				}
				t.Fatalf("首处差异 %d\ngot  %s\nwant %s", i, got[max(0, i-50):min(len(got), i+100)], want[max(0, i-50):min(len(want), i+100)])
			}
		})
	}
}

func sampleInput(x object) workInput {
	in := workInput{
		now: number(x["now"]), since: number(x["since"]), repo: x["repo"], decisions: x["decisions"], errors: rows(x["errors"]),
		titles: rows(x["titles"]), cards: rows(x["cards"]), reported: rows(x["reported"]), machines: rows(x["machines"]),
		names: obj(x["machineNames"]), shared: str(x["shared"]), changes: map[string]*change{}, commits: map[string]object{}, distance: map[string]object{},
	}
	if local, ok := x["localMachine"].(string); ok {
		in.local = &local
	}
	if x["turns"] != nil {
		in.turns = rows(x["turns"])
	}
	if x["unshared"] != nil {
		in.unshared = map[string]bool{}
		for _, id := range stringsOf(x["unshared"]) {
			in.unshared[id] = true
		}
	}
	for id, v := range obj(x["distance"]) {
		in.distance[id] = obj(v)
	}
	for id, v := range obj(x["commits"]) {
		in.commits[id] = obj(v)
	}
	for id, v := range obj(x["changes"]) {
		r := obj(v)
		c := &change{title: str(r["title"]), machine: str(r["machine"]), agent: str(r["agent"]),
			start: number(r["start"]), last: number(r["last"]), open: r["open"] == true, conflicts: int(number(r["conflicts"])),
			rejected: int(number(r["rejected"])), versions: map[string]int64{}}
		if r["conflict"] != nil {
			c.conflict = stringsOf(r["conflict"])
		}
		for rev, at := range obj(r["versions"]) {
			c.versions[rev] = number(at)
		}
		for _, l := range rows(r["landings"]) {
			c.landings = append(c.landings, landing{str(l["commit"]), str(l["agent"]), number(l["time"]), number(l["made"])})
		}
		in.changes[id] = c
	}
	return in
}
