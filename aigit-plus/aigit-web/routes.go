package main

import (
	"bufio"
	"cmp"
	"context"
	"crypto/subtle"
	"embed"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"github.com/hrhgit/aigit/aigit-plus/aigit-web-kit/page"
)

//go:embed src/page/*
var assets embed.FS

const tokenHeader = "X-Aigit-Web-Token"
const localOnly = "只答本机的名字（127.0.0.1、localhost）"

type resource struct{ mime, body string }

type handler struct {
	*hub
	token string
	stop  context.CancelFunc
	pages map[string]resource
}

func newHandler(h *hub, token string, stop context.CancelFunc) handler {
	read := func(name string) string {
		b, err := assets.ReadFile("src/page/" + name)
		if err != nil {
			panic(err)
		}
		return string(b)
	}
	return handler{h, token, stop, map[string]resource{
		"/": {"text/html", page.WorkHTML}, "/index.html": {"text/html", page.WorkHTML},
		"/work.css": {"text/css", page.BaseCSS + page.WorkCSS}, "/work.js": {"text/javascript", page.WorkJS},
		"/overview": {"text/html", strings.ReplaceAll(read("overview.html"), "{{TOKEN}}", token)},
		"/issues":   {"text/html", read("issues.html")}, "/issues.js": {"text/javascript", read("issues.js")},
		"/app.css": {"text/css", page.BaseCSS + read("app.css")}, "/app.js": {"text/javascript", read("app.js")},
		"/act.js": {"text/javascript", read("act.js") + "\n" + read("machines.js")},
	}}
}

func localHost(host string) bool {
	name, port, err := net.SplitHostPort(host)
	if err != nil {
		name = strings.TrimSuffix(strings.TrimPrefix(host, "["), "]")
		if name != host && host != "["+name+"]" {
			return false
		}
	} else if port == "" || strings.Trim(port, "0123456789") != "" {
		return false
	}
	return strings.EqualFold(name, "localhost") || name == "127.0.0.1" || name == "::1" && strings.HasPrefix(host, "[")
}

func checkToken(req *http.Request, token string, action bool) error {
	if !localHost(req.Host) {
		return kit.Errorf("host", localOnly)
	}
	origin := req.Header.Get("Origin")
	if action && req.Header.Values("Origin") == nil {
		return kit.Errorf("origin", "没有 Origin：动手要从总览的页面上发")
	}
	if req.Header.Values("Origin") != nil && !strings.EqualFold(origin, "http://"+req.Host) {
		return kit.Errorf("origin", "来源 %s 不是这个服务（http://%s）的页面", origin, req.Host)
	}
	if site := req.Header.Get("Sec-Fetch-Site"); req.Header.Values("Sec-Fetch-Site") != nil && !strings.EqualFold(site, "same-origin") {
		return kit.Errorf("origin", "浏览器说这个请求来自 %s，不是同一个页面", site)
	}
	ct, _, _ := strings.Cut(req.Header.Get("Content-Type"), ";")
	if action && !strings.EqualFold(strings.TrimSpace(ct), "application/json") {
		return kit.Errorf("content_type", "请求体要是 application/json")
	}
	if req.Header.Values(tokenHeader) == nil {
		return kit.Errorf("token", "没有口令（X-Aigit-Web-Token）")
	}
	if subtle.ConstantTimeCompare([]byte(req.Header.Get(tokenHeader)), []byte(token)) != 1 {
		return kit.Errorf("token", "口令不对：服务重启过就重新打开页面")
	}
	return nil
}

func respond(conn net.Conn, status int, mime, body string) {
	_, _ = fmt.Fprintf(conn, "HTTP/1.1 %d %s\r\nContent-Type: %s; charset=utf-8\r\nContent-Length: %d\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: frame-ancestors 'none'\r\nConnection: close\r\n\r\n%s", status, http.StatusText(status), mime, len(body), body)
}

func busy(conn net.Conn) {
	defer func() { _ = conn.Close() }()
	_ = conn.SetWriteDeadline(time.Now().Add(time.Second))
	respond(conn, 503, "application/json", `{"ok":false,"error":"busy","message":"连接数已满"}`)
	_ = conn.SetReadDeadline(time.Now().Add(100 * time.Millisecond))
	_, _ = conn.Read(make([]byte, 512))
}

func (h handler) handle(conn net.Conn) {
	// 一个连接只接一个请求，SSE 保留这个连接直接写帧。
	_ = conn.SetReadDeadline(time.Now().Add(10 * time.Second))
	const maxHead, maxBody = 16 << 10, 64 << 10
	limited := &io.LimitedReader{R: conn, N: maxHead}
	req, err := http.ReadRequest(bufio.NewReader(limited))
	if err != nil {
		return
	}
	if req.ContentLength < 0 || req.ContentLength > maxBody {
		return
	}
	limited.N = maxBody
	body, err := io.ReadAll(req.Body)
	if err != nil {
		return
	}
	_ = req.Body.Close()
	_ = conn.SetReadDeadline(time.Time{})
	send := func(status int, mime, body string) {
		_ = conn.SetWriteDeadline(time.Now().Add(30 * time.Second))
		respond(conn, status, mime, body)
	}
	jsonReply := func(status int, value object) { send(status, "application/json", encode(value)) }
	if !localHost(req.Host) {
		send(403, "text/plain", localOnly)
		return
	}
	path := req.URL.Path
	page, static := h.pages[path]
	if req.Method == "GET" && static {
		send(200, page.mime, page.body)
		return
	}
	switch path {
	case "/api/do", "/api/stop":
		if req.Method != "POST" {
			break
		}
		if err := checkToken(req, h.token, path == "/api/do"); err != nil {
			e := kit.AsError(err)
			jsonReply(403, object{"ok": false, "error": e.Code, "message": e.Message})
			return
		}
		if path == "/api/stop" {
			jsonReply(200, object{"ok": true})
			kit.Log(kit.LevelInfo, "stopped", "叫停了")
			h.stop()
			return
		}
		code, out := h.src.action(body)
		command := cmp.Or(str(out["command"]), "?")
		if out["ok"] == true {
			kit.Log(kit.LevelInfo, "action", "网页上动手 "+command+"：成了")
		} else {
			kit.Log(kit.LevelWarn, cmp.Or(str(out["error"]), "action"), "网页上动手 "+command+"：没成")
		}
		h.poke()
		jsonReply(code, out)
		return
	case "/api/stream", "/api/work", "/api/state", "/api/health", "/api/turn", "/api/card", "/api/models", "/api/sessions", "/api/issues":
		if req.Method != "GET" {
			break
		}
		switch path {
		case "/api/stream":
			h.stream(conn, req)
		case "/api/state", "/api/work":
			send(200, "application/json", h.current(path == "/api/work"))
		case "/api/health":
			seq, n := h.health()
			jsonReply(200, object{"ok": true, "seq": seq, "clients": n, "pid": os.Getpid()})
		default:
			jsonReply(h.lookup(path, req.URL.Query()))
		}
		return
	default:
		if !static || path == "/index.html" {
			jsonReply(404, object{"ok": false, "error": "not_found"})
			return
		}
	}
	jsonReply(405, object{"ok": false, "error": "method"})
}

func parseInt(s string) (int64, error) { return strconv.ParseInt(strings.TrimSpace(s), 10, 64) }

func (h handler) lookup(path string, q url.Values) (int, object) {
	switch path {
	case "/api/turn":
		start, err := parseInt(q.Get("start"))
		if err == nil && q.Has("agent") && q.Has("session") {
			if t := h.turn(q.Get("agent"), q.Get("session"), start); t != nil {
				return 200, object{"ok": true, "turn": t}
			}
		}
		return 404, object{"ok": false, "error": "not_found"}
	case "/api/issues":
		return 200, h.src.ask("issue", "list", "--all", "--main")
	case "/api/sessions":
		return 200, h.src.ask("message", "sessions")
	case "/api/card":
		if id := q.Get("id"); validID(id) {
			return 200, h.src.ask("card", "show", id, "--full", "--log", "--recent")
		}
	case "/api/models":
		on := q.Get("on")
		switch {
		case !q.Has("on") && !q.Has("all"):
			return 200, h.src.ask("agent", "models")
		case !q.Has("on") && q.Get("all") == "1":
			return 200, h.src.ask("agent", "models", "--all-machines")
		case !q.Has("all") && strings.TrimSpace(on) != "" && !strings.HasPrefix(on, "-"):
			return 200, h.src.ask("agent", "models", "--on", on)
		}
	}
	return 400, object{"ok": false, "error": "usage", "message": "请核对机器或卡号"}
}
