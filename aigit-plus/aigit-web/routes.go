package main

import (
	"cmp"
	"context"
	"crypto/subtle"
	"embed"
	"net"
	"net/http"
	"net/url"
	"os"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
	"github.com/hrhgit/aigit/aigit-plus/aigit-web-kit/page"
)

//go:embed src/page/*
var assets embed.FS

const tokenHeader = "X-Aigit-Web-Token"

type handler struct {
	*hub
	token string
	stop  context.CancelFunc
	pages map[string]webkit.Resource
}

func newHandler(h *hub, token string, stop context.CancelFunc) handler {
	read := func(name string) string {
		b, err := assets.ReadFile("src/page/" + name)
		if err != nil {
			panic(err)
		}
		return string(b)
	}
	pages := webkit.WorkAssets()
	pages["/index.html"] = pages["/"]
	pages["/overview"] = webkit.Resource{Mime: "text/html", Body: strings.ReplaceAll(read("overview.html"), "{{TOKEN}}", token)}
	pages["/issues"] = webkit.Resource{Mime: "text/html", Body: read("issues.html")}
	pages["/issues.js"] = webkit.Resource{Mime: "text/javascript", Body: read("issues.js")}
	pages["/app.css"] = webkit.Resource{Mime: "text/css", Body: page.BaseCSS + read("app.css")}
	pages["/app.js"] = webkit.Resource{Mime: "text/javascript", Body: read("app.js")}
	pages["/act.js"] = webkit.Resource{Mime: "text/javascript", Body: read("act.js") + "\n" + read("machines.js")}
	return handler{h, token, stop, pages}
}

func checkToken(req *http.Request, token string, action bool) error {
	if !webkit.LocalHost(req.Host) {
		return kit.Errorf("host", webkit.LocalOnly)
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

func (h handler) handle(conn net.Conn) {
	// 一个连接只接一个请求，SSE 保留这个连接直接写帧。
	req, body, err := webkit.ReadRequest(conn)
	if err != nil {
		return
	}
	send := func(status int, mime, body string) { webkit.Send(conn, status, mime, body) }
	jsonReply := func(status int, value object) { send(status, "application/json", encode(value)) }
	if !webkit.LocalHost(req.Host) {
		send(403, "text/plain", webkit.LocalOnly)
		return
	}
	path := req.URL.Path
	res, static := h.pages[path]
	if req.Method == "GET" && static {
		send(200, res.Mime, res.Body)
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
			return 200, h.src.ask("dispatch", "models", "--all-machines")
		case !q.Has("all") && strings.TrimSpace(on) != "" && !strings.HasPrefix(on, "-"):
			return 200, h.src.ask("dispatch", "models", "--on", on)
		}
	}
	return 400, object{"ok": false, "error": "usage", "message": "请核对机器或卡号"}
}
