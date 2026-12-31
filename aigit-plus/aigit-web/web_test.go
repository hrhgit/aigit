package main

import (
	"fmt"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
)

func TestListenAndHost(t *testing.T) {
	for raw, want := range map[string]string{"8080": "127.0.0.1:8080", "127.0.0.1:0": "127.0.0.1:0", "[::1]:9": "[::1]:9", "localhost:80": "127.0.0.1:80"} {
		if got, err := parseListen(raw); err != nil || got != want {
			t.Errorf("%s: %s, %v", raw, got, err)
		}
	}
	for raw, code := range map[string]string{"0.0.0.0:80": "not_local", "10.1.2.3:80": "not_local", "nonsense": "config", "127.0.0.1:http": "config", "localhost:": "config"} {
		if _, err := parseListen(raw); !kit.IsCode(err, code) {
			t.Errorf("%s: %v", raw, err)
		}
	}
	for host, want := range map[string]bool{"127.0.0.1:7171": true, "localhost:9000": true, "LOCALHOST": true, "[::1]:7171": true, "evil.example:7171": false, "127.0.0.1.evil.example": false, "": false} {
		if webkit.LocalHost(host) != want {
			t.Error(host)
		}
	}
}

func TestPageAndStopToken(t *testing.T) {
	if a, b := newToken(), newToken(); len(a) != 32 || a == b {
		t.Fatal("token length or uniqueness")
	}
	for _, tc := range []struct {
		key, value, code string
		action           bool
	}{
		{"", "", "", true}, {"Host", "evil.example:7171", "host", true},
		{"Origin", "", "origin", true}, {"Origin", "null", "origin", true},
		{"Origin", "http://evil.example", "origin", true}, {"Origin", "http://127.0.0.1:9999", "origin", true},
		{"Content-Type", "text/plain", "content_type", true},
		{tokenHeader, "", "token", true}, {tokenHeader, "abd", "token", true}, {tokenHeader, "ab", "token", true},
		{"Sec-Fetch-Site", "cross-site", "origin", true}, {"Sec-Fetch-Site", "same-origin", "", true},
		{"", "", "", false}, {tokenHeader, "", "token", false}, {"Origin", "http://evil.example", "origin", false},
		{"Sec-Fetch-Site", "cross-site", "origin", false}, {"Host", "127.0.0.1:evil", "host", false},
	} {
		req := httptest.NewRequest("POST", "http://127.0.0.1:7171/api/do", nil)
		req.Header.Set(tokenHeader, "abc")
		if tc.action {
			req.Header.Set("Origin", "http://"+req.Host)
			req.Header.Set("Content-Type", "application/json")
		}
		switch {
		case tc.key == "Host":
			req.Host = tc.value
		case tc.value == "":
			req.Header.Del(tc.key)
		default:
			req.Header.Set(tc.key, tc.value)
		}
		err := checkToken(req, "abc", tc.action)
		if err == nil && tc.code != "" || err != nil && !kit.IsCode(err, tc.code) {
			t.Errorf("%+v: %v", tc, err)
		}
	}
	req := httptest.NewRequest("POST", "http://localhost:9000/api/do", nil)
	req.Header.Set("Origin", "http://localhost:9000")
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set(tokenHeader, "abc")
	if err := checkToken(req, "abc", true); err != nil {
		t.Fatal(err)
	}
}

func TestSettle(t *testing.T) {
	check := func(state, detail string) object {
		_, out := settle(object{"ok": false, "pending": false}, object{"entry": 3, "state": state, "reason": "hook", "detail": object{"message": detail}})
		return out
	}
	if out := check("landed", ""); out["ok"] != true {
		t.Error(out)
	}
	rejected := check("rejected", "测试没过")
	msg := str(rejected["message"])
	if rejected["ok"] != false || rejected["error"] != "rejected" || !strings.HasPrefix(msg, "被拒：") || !strings.Contains(msg, "测试没过") || strings.Contains(msg, "aigit.pluginPath") {
		t.Error(rejected)
	}
	hint := "git config --add aigit.pluginPath"
	if out := check("rejected", "aigit-gate：没有找到程序 aigit-gate；"+hint+" <目录>"); strings.Count(str(out["message"]), hint) != 1 {
		t.Error(out)
	}
	if out := check("waiting", "等人工确认"); out["ok"] != true || out["message"] != "hook 说还要等：等人工确认" {
		t.Error(out)
	}
	if out := check("queued", ""); out["ok"] != true || out["pending"] != true {
		t.Error(out)
	}
	if entryOf(object{"entry": object{"entry": 4, "state": "queued"}})["entry"] != 4 || entryOf(object{"entry": 5, "state": "queued"})["entry"] != 5 {
		t.Fatal("entry")
	}
}

func TestPluginStateAndCulprits(t *testing.T) {
	cache := map[string]object{}
	for i := range 276 {
		id := fmt.Sprintf("%08x", i)
		cache[id] = object{"commit": id}
	}
	pruneCulprits(cache, map[string]object{"00000001": cache["00000001"]})
	if len(cache) != 1 || cache["00000001"] == nil {
		t.Fatal(len(cache))
	}
	for _, key := range []string{"", "alarms", "held"} {
		p := result{value: object{"installed": false, "alarms": []object{}, "held": []object{}}}
		if key != "" {
			p.value[key] = []object{{"kind": "failing", "dir": "/w"}}
		}
		if (pluginState(p).value == nil) != (key == "") {
			t.Error(key)
		}
	}
}

func TestLandedVersion(t *testing.T) {
	log := history{changes: map[string]*webkit.Change{}}
	apply := func(kind string, at int, data object) {
		log.apply(object{"change": "c1", "kind": kind, "time": at, "data": data})
	}
	apply("opened", 10, object{"title": "甲"})
	apply("version", 11, object{"version": "v1", "who": object{"agent": "codex/s1", "machine_id": "m1"}})
	apply("conflict_found", 50, object{"with": nil, "paths": []string{"a"}})
	c := log.changes["c1"]
	if c.Last != 11 || !slices.Equal(c.Conflict, []string{"a"}) {
		t.Fatal(c)
	}
	apply("conflict_cleared", 60, object{"with": nil})
	apply("landed", 70, object{"version": "v1", "main": "m", "who": object{"agent": nil}})
	apply("closed", 71, object{"reason": "landed"})
	if c.Open || c.Conflict != nil || c.Conflicts != 1 || !slices.Equal(c.Landings, []webkit.Landing{{Commit: "m", Agent: "codex/s1", At: 70, Made: 11}}) {
		t.Fatal(c)
	}
	log.forgetBefore(72)
	if len(log.changes) != 0 {
		t.Error(log)
	}
}

func TestLatestTestResult(t *testing.T) {
	for note, expected := range map[string]any{
		"tests: fail\n- culprit: 1234567\n\nother: hi\n\ntests: fail\ntests-culprit: ABCDEF0123\nculprit=deadbeef": "fail",
		"tests: fail\n\nother: hi\n\ntests：pass": "pass",
		"tests: pass\n\ntests: flaky":            "flaky",
		"tests: fail\n\ntests: unknown":          nil,
		"other: hi\ntests: fail":                 nil,
		"tests:pass ":                            nil,
	} {
		if got := noteTests(note); got != expected {
			t.Errorf("%q: got %v, want %v", note, got, expected)
		}
	}
}
