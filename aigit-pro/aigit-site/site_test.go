package main

import (
	"context"
	"net"
	"strings"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
	maxkit "github.com/hrhgit/aigit/aigit-pro/aigit-max/aigit-max-kit"
)

func TestParseListenAddrLoopback(t *testing.T) {
	for _, s := range []string{
		"127.0.0.1:7172",
		"127.0.0.1:0",
		"127.1.2.3:8080",
		"[::1]:7172",
		"[0:0:0:0:0:0:0:1]:0",
	} {
		ap, err := parseListenAddr(s)
		if err != nil || !ap.Addr().IsLoopback() {
			t.Errorf("%s: got (%v, %v), want loopback", s, ap, err)
		}
	}
	for _, s := range []string{
		"0.0.0.0:0",
		"192.168.1.1:7172",
		"[::]:7172",
		"[fe80::1]:7172",
	} {
		ap, err := parseListenAddr(s)
		if err != nil || ap.Addr().IsLoopback() {
			t.Errorf("%s: got (%v, %v), want non-loopback", s, ap, err)
		}
	}
	for _, bad := range []string{
		"localhost:7172",
		"127.0.0.1",
		"999.0.0.1:80",
		"127.0.0.1:99999",
		"[::1]",
		"[fe80::1%en0]:7172",
	} {
		if _, err := parseListenAddr(bad); !kit.IsCode(err, "usage") {
			t.Errorf("%s: expected usage error, got %v", bad, err)
		}
	}
}

func TestSummaryFormatting(t *testing.T) {
	empty := summary(webkit.Object{"machines": []webkit.Object{}, "sessions": []webkit.Object{}, "errors": []webkit.Object{}})
	if empty != "还没有工作记录" {
		t.Fatalf("empty summary = %q", empty)
	}
	text := summary(webkit.Object{
		"machines": []webkit.Object{{"machine": "m1", "name": "box-a"}},
		"sessions": []webkit.Object{{"machine": "m1", "session": "s1", "title": "修一处", "turns": []webkit.Object{{}}, "changes": []webkit.Object{{}, {}}}},
		"errors":   []webkit.Object{{"machine": "m2", "message": "损坏"}},
	})
	want := "box-a\n  修一处  1 次请求，2 个改动\n\"m2\"：\"损坏\""
	if text != want {
		t.Fatalf("got:\n%s\nwant:\n%s", text, want)
	}
}

func TestCommitRecordAndOpenTitle(t *testing.T) {
	oid := strings.Repeat("a", 40)
	id, meta, ok := parseCommitRecord(
		"1111111111111111111111111111111111111111\x1f1700000000\x1fsubject\n\nAigit-Change: c1\nAigit-Version: " + oid + "\nAigit-Machine: m1 box-m1\nAigit-Agent: codex/s1\n",
	)
	if !ok || id != "1111111111111111111111111111111111111111" || meta.time != 1700000000 || meta.machine != "m1" || meta.agent != "codex/s1" || meta.change != "c1" || meta.version != oid {
		t.Fatalf("unexpected meta: %q %+v ok=%v", id, meta, ok)
	}
	if got := openTitle(webkit.Object{"files": []string{"a.go", "b.go", "c.go"}, "files_total": int64(4)}); got != "a.go、b.go 等 4 个文件" {
		t.Fatalf("openTitle = %q", got)
	}
	if got := openTitle(webkit.Object{"files": []string{"a.go", "b.go"}, "files_total": int64(2)}); got != "a.go、b.go" {
		t.Fatalf("openTitle = %q", got)
	}
}

func TestTurnAndSessionObjectsUnwrapPointers(t *testing.T) {
	end := uint64(120)
	idle := int64(90)
	turns := turnObjects([]maxkit.SharedTurn{
		{Agent: "codex", Session: "s1", Start: 100, End: &end, State: maxkit.TurnDone},
		{Agent: "codex", Session: "s1", Start: 130, End: nil, State: maxkit.TurnRunning},
	})
	if n, ok := webkit.Integer(turns[0]["end"]); !ok || n != 120 {
		t.Fatalf("finished turn end not integer: %#v", turns[0]["end"])
	}
	if turns[1]["end"] != nil {
		t.Fatalf("running turn end must be untyped nil, got %#v", turns[1]["end"])
	}
	sessions := sessionObjects([]maxkit.AgentSession{
		{Agent: "codex", Session: "s1", Dir: "/w", IdleSince: &idle},
		{Agent: "codex", Session: "s2", Dir: "/w", IdleSince: nil},
	})
	if n, ok := webkit.Integer(sessions[0]["idle_since"]); !ok || n != 90 {
		t.Fatalf("idle_since not integer: %#v", sessions[0]["idle_since"])
	}
	if sessions[1]["idle_since"] != nil {
		t.Fatalf("nil idle_since must be untyped nil, got %#v", sessions[1]["idle_since"])
	}
}

func TestReadOnlyServerRejectsAllNonGetRequests(t *testing.T) {
	assets := webkit.WorkAssets()
	for _, tc := range []struct {
		raw, status string
	}{
		{"POST /api/do HTTP/1.1\r\nHost: 127.0.0.1:7172\r\nContent-Length: 2\r\n\r\n{}", "HTTP/1.1 405 "},
		{"POST /api/stop HTTP/1.1\r\nHost: 127.0.0.1:7172\r\nContent-Length: 0\r\n\r\n", "HTTP/1.1 405 "},
		{"POST /api/work HTTP/1.1\r\nHost: 127.0.0.1:7172\r\nContent-Length: 0\r\n\r\n", "HTTP/1.1 405 "},
		{"PUT /api/stream HTTP/1.1\r\nHost: 127.0.0.1:7172\r\nContent-Length: 0\r\n\r\n", "HTTP/1.1 405 "},
		{"DELETE / HTTP/1.1\r\nHost: 127.0.0.1:7172\r\n\r\n", "HTTP/1.1 405 "},
		{"GET /overview HTTP/1.1\r\nHost: 127.0.0.1:7172\r\n\r\n", "HTTP/1.1 404 "},
		{"GET /api/work HTTP/1.1\r\nHost: evil.invalid\r\n\r\n", "HTTP/1.1 403 "},
		{"GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:7172\r\n\r\n", "HTTP/1.1 200 "},
	} {
		server, client := net.Pipe()
		done := make(chan struct{})
		go func() {
			defer close(done)
			defer func() { _ = server.Close() }()
			answer(context.Background(), server, &pages{}, assets)
		}()
		_, _ = client.Write([]byte(tc.raw))
		buf := make([]byte, 2048)
		n, _ := client.Read(buf)
		_ = client.Close()
		<-done
		resp := string(buf[:n])
		if !strings.HasPrefix(resp, tc.status) {
			t.Errorf("%q -> %q, want prefix %q", tc.raw, resp, tc.status)
		}
	}
}
