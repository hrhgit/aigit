package webkit

import (
	"net"
	"strings"
	"testing"
)

func TestLocalHost(t *testing.T) {
	for host, want := range map[string]bool{
		"127.0.0.1:7171":         true,
		"localhost:9000":         true,
		"LOCALHOST":              true,
		"[::1]:7171":             true,
		"[::1]":                  true,
		"evil.example:7171":      false,
		"127.0.0.1.evil.example": false,
		"::1":                    false,
		"127.0.0.1:evil":         false,
		"":                       false,
	} {
		if got := LocalHost(host); got != want {
			t.Errorf("LocalHost(%q) = %v, want %v", host, got, want)
		}
	}
}

func TestReadRequestAndRespondHeaders(t *testing.T) {
	server, client := net.Pipe()
	defer func() { _ = server.Close() }()
	defer func() { _ = client.Close() }()

	go func() {
		_, _ = client.Write([]byte("GET /api/work HTTP/1.1\r\nHost: 127.0.0.1:7172\r\n\r\n"))
	}()
	req, body, err := ReadRequest(server)
	if err != nil {
		t.Fatal(err)
	}
	if req.Method != "GET" || req.URL.Path != "/api/work" || len(body) != 0 {
		t.Fatalf("unexpected request: %s %s body=%q", req.Method, req.URL.Path, body)
	}

	done := make(chan string, 1)
	go func() {
		buf := make([]byte, 1024)
		n, _ := client.Read(buf)
		done <- string(buf[:n])
	}()
	Respond(server, 200, "application/json", `{"ok":true}`)
	_ = server.Close()
	raw := <-done
	for _, want := range []string{
		"HTTP/1.1 200 OK\r\n",
		"Content-Type: application/json; charset=utf-8\r\n",
		"Cache-Control: no-store\r\n",
		"X-Content-Type-Options: nosniff\r\n",
		"X-Frame-Options: DENY\r\n",
		"Content-Security-Policy: frame-ancestors 'none'\r\n",
		"Connection: close\r\n",
		`{"ok":true}`,
	} {
		if !strings.Contains(raw, want) {
			t.Errorf("missing %q in %q", want, raw)
		}
	}
}

func TestWorkAssetsAndSSEFrames(t *testing.T) {
	assets := WorkAssets()
	if !strings.Contains(assets["/"].Body, "这里不算冲突") || assets["/work.css"].Mime != "text/css" || assets["/work.js"].Mime != "text/javascript" {
		t.Fatal("unexpected work assets")
	}
	if got := WorkFrame(3); got != "event: work\ndata: {\"rev\":3}\n\n" {
		t.Fatalf("WorkFrame: %q", got)
	}
	if !strings.Contains(SSEStart, "text/event-stream") || !strings.Contains(SSEStart, "retry: 2000\n\n") {
		t.Fatalf("SSEStart: %q", SSEStart)
	}
}
