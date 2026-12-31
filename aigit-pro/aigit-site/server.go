package main

import (
	"context"
	"net"
	"net/netip"
	"os"
	"os/signal"
	"strings"
	"sync"
	"syscall"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
)

const pollInterval = 250 * time.Millisecond

// parseListenAddr 按严格 IP:端口 格式解析监听地址（IPv4 或带方括号的 IPv6）。
func parseListenAddr(raw string) (netip.AddrPort, error) {
	ap, err := netip.ParseAddrPort(strings.TrimSpace(raw))
	if err != nil || ap.Addr().Zone() != "" {
		return netip.AddrPort{}, kit.Errorf("usage", "无效的监听地址：%s", raw)
	}
	return ap, nil
}

type pages struct {
	mu       sync.Mutex
	site     *site
	lastPoll time.Time
}

func (p *pages) work() (string, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	view, err := p.site.work()
	if err != nil {
		return "", err
	}
	return webkit.Encode(view), nil
}

func (p *pages) pollRev(force bool) (int64, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if force || p.lastPoll.IsZero() || time.Since(p.lastPoll) >= pollInterval {
		if _, err := p.site.work(); err != nil {
			return 0, err
		}
		p.lastPoll = time.Now()
	}
	return p.site.rev, nil
}

func serveSite(s *site, addr netip.AddrPort, asJSON bool) error {
	if !addr.Addr().IsLoopback() {
		return kit.Errorf("listen", "只允许监听本机回环地址")
	}
	listener, err := net.Listen("tcp", addr.String())
	if err != nil {
		return kit.Errorf("listen", "%v", err)
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	go func() {
		<-ctx.Done()
		_ = listener.Close()
	}()

	url := "http://" + listener.Addr().String() + "/"
	if asJSON {
		kit.Line(webkit.Encode(webkit.Object{"ok": true, "url": url}))
	} else {
		kit.Line(url)
	}

	assets := webkit.WorkAssets()
	p := &pages{site: s}
	slots := make(chan struct{}, 128)
	var wg sync.WaitGroup
	for {
		conn, err := listener.Accept()
		if err != nil {
			break
		}
		select {
		case slots <- struct{}{}:
			wg.Go(func() {
				defer func() {
					<-slots
					_ = conn.Close()
				}()
				answer(ctx, conn, p, assets)
			})
		default:
			wg.Go(func() { webkit.Busy(conn) })
		}
	}
	stop()
	wg.Wait()
	return nil
}

func answer(ctx context.Context, conn net.Conn, p *pages, assets map[string]webkit.Resource) {
	req, _, err := webkit.ReadRequest(conn)
	if err != nil {
		return
	}
	if !webkit.LocalHost(req.Host) {
		webkit.Send(conn, 403, "application/json", "")
		return
	}
	if req.Method != "GET" {
		webkit.Send(conn, 405, "application/json", "")
		return
	}
	if res, ok := assets[req.URL.Path]; ok {
		webkit.Send(conn, 200, res.Mime, res.Body)
		return
	}
	switch req.URL.Path {
	case "/api/health":
		webkit.Send(conn, 200, "application/json", `{"ok":true}`)
	case "/api/work":
		body, err := p.work()
		if err != nil {
			e := kit.AsError(err)
			kit.Log(kit.LevelError, e.Code, e.Message)
			webkit.Send(conn, 503, "application/json", webkit.Encode(webkit.Object{
				"ok": false, "error": e.Code, "message": e.Message,
			}))
			return
		}
		webkit.Send(conn, 200, "application/json", body)
	case "/api/stream":
		streamWork(ctx, conn, p)
	default:
		webkit.Send(conn, 404, "application/json", "")
	}
}

func streamWork(ctx context.Context, conn net.Conn, p *pages) {
	closed := webkit.WatchClose(conn)
	send := func(frame string) bool { return webkit.WriteSSE(conn, 30*time.Second, frame) }
	if !send(webkit.SSEStart) || !send(webkit.HelloWorkFrame) {
		return
	}
	var sent int64
	lastWrite := time.Now()
	ticker := time.NewTicker(pollInterval)
	defer ticker.Stop()
	for {
		rev, err := p.pollRev(sent == 0)
		if err != nil {
			e := kit.AsError(err)
			kit.Log(kit.LevelError, e.Code, e.Message)
			return
		}
		if rev != sent {
			if !send(webkit.WorkFrame(rev)) {
				return
			}
			sent = rev
			lastWrite = time.Now()
		} else if time.Since(lastWrite) >= webkit.SSEKeepalive {
			if !send(webkit.SSEPing) {
				return
			}
			lastWrite = time.Now()
		}
		select {
		case <-closed:
			return
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}
