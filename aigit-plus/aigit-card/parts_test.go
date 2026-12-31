package main

import (
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

type partLab struct {
	*kittest.Repo
	t    *testing.T
	a, b string
}

func newPartLab(t *testing.T) *partLab {
	t.Helper()
	t.Parallel()
	r := kittest.New(t)
	r.Install("aigit-card", kittest.Program(t, "aigit-card", "aigit-plus/aigit-card"))
	r.Write(filepath.Join(r.Dir, "shared.txt"), "one\ntwo\nthree\n")
	r.Git("add", ".")
	r.Git("commit", "-qm", "initial")
	r.Aigit("init")
	lab := &partLab{Repo: r, t: t, a: filepath.Join(r.Root, "a"), b: filepath.Join(r.Root, "b")}
	r.Aigit("connect", lab.a)
	r.Aigit("connect", lab.b)
	return lab
}

func (l *partLab) try(agent, dir string, args ...string) kittest.Out {
	l.t.Helper()
	l.Env = []string{"AIGIT_AGENT=" + agent}
	return l.Run(dir, "aigit", append(args, "--json")...)
}

func (l *partLab) as(agent, dir string, args ...string) object {
	l.t.Helper()
	out := l.try(agent, dir, args...)
	if out.Code != 0 || out.JSON["ok"] != true {
		l.t.Fatalf("%v: %s%s", args, out.Stdout, out.Stderr)
	}
	return out.JSON
}

func (l *partLab) open(agent, dir string, args ...string) string {
	l.t.Helper()
	return l.as(agent, dir, append([]string{"card", "new", "--goal", "目标"}, args...)...)["card"].(object)["id"].(string)
}

func (l *partLab) show(id string) object {
	l.t.Helper()
	return l.as("codex/viewer", l.b, "card", "show", id)["card"].(object)
}

func (l *partLab) states(id string) map[string]string {
	l.t.Helper()
	states := map[string]string{}
	rows, _ := l.show(id)["parts"].([]any)
	for _, raw := range rows {
		row := raw.(object)
		states[row["name"].(string)] = row["state"].(string)
	}
	return states
}

func (l *partLab) expect(id, state string) {
	l.t.Helper()
	if c := l.show(id); c["state"] != state {
		l.t.Fatalf("%s 应为 %s：%s", id, state, encode(c))
	}
}

func TestPartLandsAndReleasesOnlyItsWaiters(t *testing.T) {
	l := newPartLab(t)
	id := l.open("codex/a", l.a, "--part", "接口=加目录参数", "--part", "网页")
	first := l.open("codex/x", l.b, "--after", id+":接口")
	second := l.open("codex/y", l.b, "--after", id[:6]+":网页")
	whole := l.open("codex/z", l.b, "--after", id)
	l.Write(filepath.Join(l.a, "api.txt"), "v1")
	out := l.as("codex/a", l.a, "card", "done", "--part", "接口")
	if out["land"].(object)["ok"] != true || out["card"].(object)["state"] != "active" {
		t.Fatal(string(encode(out)))
	}
	if got := l.Git("show", mainRef+":api.txt"); got != "v1" {
		t.Fatal(got)
	}
	if subject := l.Git("log", "-1", "--format=%s", mainRef); subject != "接口：加目录参数" {
		t.Error(subject)
	}
	l.expect(first, "active")
	l.expect(second, "waiting")
	l.expect(whole, "waiting")
	if got, want := l.states(id), map[string]string{"接口": "ready", "网页": "open"}; !reflect.DeepEqual(got, want) {
		t.Error(got)
	}
	if got := l.show(second)["waiting_for"]; !reflect.DeepEqual(got, []any{id + ":网页"}) {
		t.Error(got)
	}
	// 后面还没落地的改动不影响已经交付的模块。
	l.Write(filepath.Join(l.a, "page.txt"), "wip")
	l.as("codex/a", l.a, "publish")
	if got := l.states(id)["接口"]; got != "ready" {
		t.Error(got)
	}
	// 没标记的模块等整张卡做完。
	l.as("codex/a", l.a, "land", "-m", "page")
	l.expect(second, "waiting")
	l.as("codex/a", l.a, "card", "done", "--result", "都好了")
	l.expect(second, "active")
	l.expect(whole, "active")
}

func TestPartReportsRevert(t *testing.T) {
	l := newPartLab(t)
	id := l.open("codex/a", l.a, "--part", "接口", "--part", "网页")
	l.Write(filepath.Join(l.a, "api.txt"), "v1")
	l.as("codex/a", l.a, "card", "done", "--part", "接口")
	l.as("codex/a", l.a, "revert", l.Git("rev-parse", mainRef))
	next := l.open("codex/x", l.b, "--after", id+":接口")
	if c := l.show(next); c["reason"] != "blocked" || !strings.Contains(c["result"].(string), "撤回") {
		t.Fatal(string(encode(c)))
	}
	if got := l.states(id)["接口"]; got != "reverted" {
		t.Error(got)
	}
}

// 标记时撞上主干没落成。解好、改过原来的内容再落地，等它的卡自动放行。
func TestPartMarkedBeforeItsConflictIsResolved(t *testing.T) {
	l := newPartLab(t)
	id := l.open("codex/a", l.a, "--part", "接口", "--part", "网页")
	next := l.open("codex/x", l.b, "--after", id+":接口")
	l.Write(filepath.Join(l.a, "shared.txt"), "one\nmine\nthree\n")
	l.as("codex/a", l.a, "publish")
	l.Write(filepath.Join(l.b, "shared.txt"), "one\ntheirs\nthree\n")
	l.as("codex/peer", l.b, "land", "-m", "peer")
	out := l.as("codex/a", l.a, "card", "done", "--part", "接口")
	if out["land"].(object)["ok"] != false || !strings.Contains(out["note"].(string), "没有落地") {
		t.Fatal(string(encode(out)))
	}
	l.expect(next, "waiting")
	if got := l.states(id)["接口"]; got != "waiting" {
		t.Error(got)
	}
	_ = l.try("codex/a", l.a, "merge")
	l.Write(filepath.Join(l.a, "shared.txt"), "one\nboth\nthree\n")
	l.as("codex/a", l.a, "land", "-m", "resolved")
	l.expect(next, "active")
	l.expect(id, "active")
}

func TestPartUsage(t *testing.T) {
	l := newPartLab(t)
	id := l.open("codex/a", l.a, "--part", "接口", "--part", "网页")
	plain := l.open("codex/x", l.b)
	for _, tc := range []struct {
		code string
		args []string
	}{
		{"usage", []string{"new", "--goal", "重名", "--part", "甲=1", "--part", "甲=2"}},
		{"usage", []string{"new", "--goal", "没名字", "--part", "=说明"}},
		{"usage", []string{"done"}},
		{"usage", []string{"done", "--part", "接口", "--result", "好了"}},
		{"no_part", []string{"new", "--goal", "写错", "--after", id + ":借口"}},
		{"no_part", []string{"new", "--goal", "没分", "--after", plain + ":接口"}},
		{"no_part", []string{"done", "--part", "借口"}},
	} {
		out := l.try("codex/a", l.a, append([]string{"card"}, tc.args...)...)
		if out.Code == 0 || out.Error() != tc.code {
			t.Errorf("%v: %s%s", tc.args, out.Stdout, out.Stderr)
		}
	}
	l.expect(id, "active")
}

// 换机时已经交付的模块跟着走，还没落地的由接手的一方再标。
func TestDeliveredPartsTravel(t *testing.T) {
	c := dispatched()
	c.Parts = []part{{Name: "甲"}, {Name: "乙"}, {Name: "丙"}}
	at := now()
	for _, name := range []string{"甲", "乙", "丙"} {
		c.markPart(name, at, &versionBoundary{})
	}
	c.resetParts()
	c.donePart("甲").work.land(landedVersion{Version: "v", MainCommit: "m"})
	c.donePart("乙").work.pending = []string{"change"}
	got := c.deliveredParts()
	names := []string{}
	for _, d := range got {
		names = append(names, d.Name)
	}
	if !slices.Equal(names, []string{"甲", "丙"}) || got[0].Until != nil || (*got[0].Delivery)[0].Commit != "m" || len(*got[1].Delivery) != 0 {
		t.Fatal(string(encode(got)))
	}
}

// 回归：2026-12-30-card-stuck-after-peer-records-later-edits。
func TestPeerRecordingLaterEditsStillFinishesTheCard(t *testing.T) {
	l := newPartLab(t)
	id := l.open("codex/a", l.a)
	l.Write(filepath.Join(l.a, "shared.txt"), "one\ndraft\nthree\n")
	l.as("codex/a", l.a, "publish")
	l.Write(filepath.Join(l.a, "shared.txt"), "one\nfinal\nthree\n")
	l.as("codex/peer", l.a, "land", "-m", "both")
	l.as("codex/a", l.a, "card", "done", "--result", "好了")
	l.expect(id, "closed")
}

func TestPeerDroppingTheEditKeepsTheCardOpen(t *testing.T) {
	l := newPartLab(t)
	id := l.open("codex/a", l.a)
	l.Write(filepath.Join(l.a, "shared.txt"), "one\nmine\nthree\n")
	l.as("codex/a", l.a, "publish")
	l.Write(filepath.Join(l.a, "shared.txt"), "one\ntwo\nthree\nfour\n")
	l.as("codex/peer", l.a, "land", "-m", "peer")
	l.as("codex/a", l.a, "card", "done", "--result", "好了")
	l.expect(id, "active")
}

// 回归：2026-12-30-card-reused-dir-replaces-dispatch。
func TestOldSessionDoesNotReplaceADispatchedCardInItsDirectory(t *testing.T) {
	l := newPartLab(t)
	root := filepath.Join(l.Dir, ".git", "aigit", "card")
	c := queue("deadbeef", plan{Goal: ptr("派工"), To: ptr("codex")}, nil, l.Git("rev-parse", mainRef))
	c.State, c.Dir, c.Execution = active, normalize(l.a), ptr("run")
	if err := c.save(root); err != nil {
		t.Fatal(err)
	}
	l.open("codex/old", l.a)
	got, err := readCard(root, c.ID)
	if err != nil || got.State != active {
		t.Fatal(err, string(encode(got)))
	}
}
