package webkit

import (
	"os"
	"slices"
	"strings"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func TestWorkSamples(t *testing.T) {
	data, err := os.ReadFile("samples/work.json")
	if err != nil {
		t.Fatal(err)
	}
	var samples []Object
	if err := kit.Decode(data, &samples); err != nil {
		t.Fatal(err)
	}
	for _, sample := range samples {
		t.Run(Str(sample["name"]), func(t *testing.T) {
			in := sampleInput(Obj(sample["input"]))
			got, want := Encode(in.Build()), Encode(sample["expected"])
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

func sampleInput(x Object) WorkInput {
	in := WorkInput{
		Now: Number(x["now"]), Since: Number(x["since"]), Repo: x["repo"], Decisions: x["decisions"], Errors: Rows(x["errors"]),
		Titles: Rows(x["titles"]), Cards: Rows(x["cards"]), Reported: Rows(x["reported"]), Machines: Rows(x["machines"]),
		Names: Obj(x["machineNames"]), Shared: Str(x["shared"]), Changes: map[string]*Change{}, Commits: map[string]Object{}, Distance: map[string]Object{},
	}
	if local, ok := x["localMachine"].(string); ok {
		in.Local = &local
	}
	if x["turns"] != nil {
		in.Turns = Rows(x["turns"])
	}
	if x["unshared"] != nil {
		in.Unshared = map[string]bool{}
		for _, id := range StringsOf(x["unshared"]) {
			in.Unshared[id] = true
		}
	}
	for id, v := range Obj(x["distance"]) {
		in.Distance[id] = Obj(v)
	}
	for id, v := range Obj(x["commits"]) {
		in.Commits[id] = Obj(v)
	}
	for id, v := range Obj(x["changes"]) {
		r := Obj(v)
		c := &Change{
			Title: Str(r["title"]), Agent: Str(r["agent"]),
			Start: Number(r["start"]), Last: Number(r["last"]), Open: r["open"] == true,
			Conflicts: int(Number(r["conflicts"])), Rejected: int(Number(r["rejected"])),
			Versions: map[string]int64{},
		}
		if machine, ok := r["machine"].(string); ok {
			c.Machine = &machine
		}
		if r["conflict"] != nil {
			c.Conflict = StringsOf(r["conflict"])
		}
		for rev, at := range Obj(r["versions"]) {
			c.Versions[rev] = Number(at)
		}
		for _, l := range Rows(r["landings"]) {
			c.Landings = append(c.Landings, Landing{Commit: Str(l["commit"]), Agent: Str(l["agent"]), At: Number(l["time"]), Made: Number(l["made"])})
		}
		in.Changes[id] = c
	}
	return in
}

func ptr(s string) *string { return &s }

type workCase struct {
	local    *string
	changes  map[string]*Change
	machines []Object
	turns    []Object
	reported []Object
	cards    []Object
}

func newWorkCase(changes map[string]*Change) *workCase {
	if changes == nil {
		changes = map[string]*Change{}
	}
	return &workCase{local: ptr("me"), changes: changes, turns: []Object{}}
}

func (c *workCase) view() Object {
	in := WorkInput{
		Now: 1000, Since: 0, Local: c.local, Repo: nil, Decisions: []Object{},
		Machines: c.machines, Names: Object{}, Turns: c.turns, Reported: c.reported, Cards: c.cards,
		Titles:  []Object{{"agent": "codex", "session": "s1", "title": "会话标题", "dir": "/w"}},
		Changes: c.changes, Commits: map[string]Object{}, Unshared: map[string]bool{"m2": true},
		Distance: map[string]Object{}, Errors: []Object{},
	}
	return in.Build()
}

func makeTurn(start int64, end any) Object {
	return Object{
		"agent": "codex", "session": "s1", "dir": "/w/a", "start": start, "end": end,
		"state": "done", "text": strings.Repeat("字", 500), "reply": nil, "last_seen": end,
	}
}

func landedChange(id string, made, at int64, commit, agent string) *Change {
	return &Change{
		Title: id, Machine: ptr("me"), Agent: agent, Start: made, Last: at, Open: false,
		Versions: map[string]int64{"v": made},
		Landings: []Landing{{Commit: commit, Agent: agent, At: at, Made: made}},
	}
}

func TestTwoMachinesAtSameCommitKeepCachedDistance(t *testing.T) {
	machines := []Object{{"main": "local"}, {"main": "local"}}
	key := "local\x00shared"
	dist := Object{"ahead": 1, "behind": 2}
	got := MeasureDistance(&kit.Git{}, machines, "shared", map[string]Object{key: dist})
	if Encode(got[key]) != Encode(dist) {
		t.Fatalf("got %v, want %v", got[key], dist)
	}
}

func TestCommitLogParsingAndCachePruning(t *testing.T) {
	cache := map[string]Object{"known": {"subject": "已存"}, "expired": {"subject": "旧记录"}}
	ParseCommitLog("\x1eaa\x1f标题\x1f\x00\na b.rs\x00中文.md\x00\x1ebb\x1f空\x1f\x00", cache)
	if !slices.Equal(StringsOf(cache["aa"]["files"]), []string{"a b.rs", "中文.md"}) {
		t.Fatalf("unexpected files: %v", cache["aa"])
	}
	if Number(cache["bb"]["files_total"]) != 0 || cache["cc"] != nil {
		t.Fatalf("unexpected bb/cc: %v", cache)
	}
	LoadCommits(&kit.Git{}, cache, map[string]bool{"known": true, "aa": true})
	if cache["expired"] != nil || cache["known"] == nil {
		t.Fatalf("prune failed: %v", cache)
	}
}

func TestLandingBelongsToVersionRequest(t *testing.T) {
	c := newWorkCase(map[string]*Change{
		"c1": landedChange("c1", 150, 320, "m1", "codex/s1"),
		"c2": landedChange("c2", 160, 310, "m0", "codex/s1"),
	})
	c.turns = []Object{makeTurn(300, int64(400)), makeTurn(100, int64(200))}
	v := c.view()
	s := Rows(v["sessions"])[0]
	if s["title"] != "会话标题" {
		t.Fatal(s["title"])
	}
	turns := Rows(s["turns"])
	if Number(turns[0]["start"]) != 100 {
		t.Fatal(turns[0]["start"])
	}
	landings := Rows(turns[0]["landings"])
	if landings[0]["commit"] != "m0" || landings[1]["commit"] != "m1" || landings[1]["shared"] != true {
		t.Fatal(landings)
	}
	if len(Rows(turns[1]["landings"])) != 0 || len(Rows(s["changes"])) != 0 {
		t.Fatal(s)
	}
	if len([]rune(Str(turns[0]["text"]))) != 400 {
		t.Fatal(len([]rune(Str(turns[0]["text"]))))
	}
}

func TestWorkWithoutKnownRequestListedSeparately(t *testing.T) {
	c := newWorkCase(map[string]*Change{
		"c1": landedChange("c1", 50, 60, "m2", "codex/s1"),
		"c2": landedChange("c2", 500, 510, "m3", ""),
	})
	c.turns = []Object{makeTurn(100, int64(200))}
	sessions := Rows(c.view()["sessions"])
	find := func(session string) Object {
		for _, s := range sessions {
			if s["session"] == session {
				return s
			}
		}
		t.Fatalf("missing session %q", session)
		return nil
	}
	known := Rows(find("s1")["changes"])[0]
	if known["change"] != "c1" || known["turn"] != nil || Rows(known["landings"])[0]["shared"] != false {
		t.Fatal(known)
	}
	unknown := find("")
	if unknown["agent"] != "" || Rows(unknown["changes"])[0]["change"] != "c2" {
		t.Fatal(unknown)
	}
}

func TestOpenConflictPointsBackToRequest(t *testing.T) {
	ch := &Change{
		Title: "t", Machine: ptr("me"), Agent: "codex/s1", Start: 110, Last: 120, Open: true,
		Conflict: []string{"a"}, Conflicts: 1, Versions: map[string]int64{"v": 120},
	}
	c := newWorkCase(map[string]*Change{"c": ch})
	c.turns = []Object{makeTurn(100, int64(200)), makeTurn(300, nil)}
	out := Rows(Rows(c.view()["sessions"])[0]["changes"])[0]
	if Number(out["turn"]) != 100 || Number(out["end"]) != 120 || out["open"] != true || !slices.Equal(StringsOf(out["conflict"]), []string{"a"}) {
		t.Fatal(out)
	}
}

func TestRemoteMachinesAndSiteMode(t *testing.T) {
	c := newWorkCase(nil)
	row := func(id string, gone bool) Object {
		return Object{"machine": id, "name": id, "site": "x", "written": int64(9), "main": nil, "forgotten": gone}
	}
	c.machines = []Object{row("old", false), row("new", false), row("me", false), row("gone", true)}
	reportedTurn := Object{"agent": "codex", "session": "r", "start": int64(5), "end": int64(6), "state": "done"}
	c.reported = []Object{
		{"machine": "me", "local": true, "turns": []Object{reportedTurn}, "sessions": []Object{}},
		{"machine": "old", "local": false, "turns": nil, "sessions_at": int64(7), "sessions": []Object{}},
		{"machine": "new", "local": false, "turns": []Object{reportedTurn}, "sessions_at": int64(8), "sessions": []Object{{"agent": "codex", "session": "r", "dir": "/r", "title": "远处"}}},
	}
	v := c.view()
	machines := Rows(v["machines"])
	if len(machines) != 3 || machines[0]["machine"] != "me" || machines[0]["turns"] != true || machines[1]["turns"] != false || machines[2]["turns"] != true {
		t.Fatal(machines)
	}
	sessions := Rows(v["sessions"])
	if len(sessions) != 1 || sessions[0]["title"] != "远处" || sessions[0]["dir"] != "/r" || Rows(sessions[0]["turns"])[0]["text"] != nil {
		t.Fatal(sessions)
	}

	// site 模式（Local == nil）：所有上报都按远端处理，且显式空机器号的变化补入未知机器行。
	site := newWorkCase(map[string]*Change{
		"plain": {Title: "plain", Machine: ptr(""), Start: 50, Last: 50, Landings: []Landing{{Commit: "c0", At: 50, Made: 50}}},
	})
	site.local = nil
	site.turns = nil
	site.machines = []Object{{"machine": "one", "self": true}, {"machine": "two"}}
	site.reported = []Object{
		{"machine": "one", "local": true, "turns": []Object{makeTurn(10, int64(20))}},
		nil,
		{"machine": "two", "turns": []Object{makeTurn(30, int64(40))}},
	}
	sv := site.view()
	if sv["recording"] != false || sv["has_overview"] != false || sv["has_conflicts"] != false {
		t.Fatal(sv)
	}
	sm := Rows(sv["machines"])
	if len(sm) != 3 || sm[0]["machine"] != "one" || sm[1]["machine"] != "two" || sm[2]["machine"] != "" {
		t.Fatal(sm)
	}
	if sm[0]["local"] != false || sm[0]["turns"] != true || sm[1]["local"] != false || sm[1]["turns"] != true || sm[2]["turns"] != false {
		t.Fatal(sm)
	}
}

func TestCardsAndTasksAndWait(t *testing.T) {
	c := newWorkCase(map[string]*Change{
		"c1": landedChange("c1", 150, 180, "m1", "codex/s1"),
		"c2": landedChange("c2", 520, 530, "m2", "codex/orphan"),
	})
	c.turns = []Object{
		makeTurn(100, int64(200)),
		{"agent": "codex", "session": "qa", "dir": "/w/qa", "start": int64(300), "end": int64(350), "state": "done", "text": "只问个问题", "reply": "纯回答", "last_seen": int64(350)},
	}
	c.cards = []Object{
		{"id": "card1", "auto": false, "state": "closed", "reason": "done", "agent": "codex/s1", "dir": "/w/a", "goal": "修模块 A", "start": int64(90), "end": int64(210), "last": int64(210), "files": []string{"src/a/"}, "actual": []string{"src/a/lib.rs"}, "actual_total": int64(1), "landed": []string{"m1"}, "pending": []string{}},
		{"id": "cardq", "auto": false, "state": "waiting", "agent": nil, "dir": "", "title": "排队", "goal": "排队任务", "start": int64(400), "published": int64(400), "last": int64(400), "to": "codex", "wait": Object{"reason": "quota", "check_at": int64(1600), "since": int64(400)}, "files": []string{"docs/"}, "actual": []string{}, "actual_total": int64(0), "landed": []string{}, "pending": []string{}},
		{"id": "cardauto", "auto": true, "state": "active", "agent": "codex/s2", "dir": "/w/b", "goal": "自动建卡", "start": int64(450), "last": int64(460), "files": []string{"src/b.rs"}, "actual": []string{"src/b.rs"}, "actual_total": int64(1), "landed": []string{}, "pending": []string{}},
	}
	tasks := Rows(c.view()["tasks"])
	var ids []string
	for _, task := range tasks {
		ids = append(ids, Str(task["id"]))
	}
	if !slices.Equal(ids, []string{"cardauto", "cardq", "chg-c2", "card1"}) {
		t.Fatalf("unexpected task order: %v", ids)
	}
	wait := Obj(tasks[1]["wait"])
	if wait["reason"] != "quota" || Number(wait["check_at"]) != 1600 {
		t.Fatalf("wait not preserved: %v", wait)
	}
	if tasks[1]["agent"] != "codex" || len(Rows(tasks[3]["turns"])) != 1 {
		t.Fatal(tasks)
	}
	if _, has := tasks[3]["title"]; has || tasks[1]["title"] != "排队" {
		t.Fatal(tasks)
	}
}
