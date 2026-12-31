package main

import (
	"context"
	"fmt"
	"net"
	"os"
	"sync"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
)

func (s service) serve(nonce string) error {
	watch, err := s.runServer(nonce)
	if err != nil {
		failure := kit.AsError(err)
		_ = s.write("start-failed.json", object{"nonce": nonce, "error": failure.Code, "message": failure.Message})
		return err
	}
	// 新程序也从 _serve 进来，交接前已收完子进程并放锁。
	if watch.Changed() {
		return watch.Handoff()
	}
	return nil
}

func (s service) runServer(nonce string) (*kit.ExeWatch, error) {
	lock, err := kit.TryLock(s.path("server.lock"))
	if err != nil {
		return nil, err
	}
	if lock == nil {
		return nil, kit.Errorf("already_running", "已经有一个服务在跑")
	}
	defer lock.Unlock()
	info := object{"state": "starting", "nonce": nonce, "pid": os.Getpid(), "started": time.Now().Unix()}
	if err := s.write("server.json", info); err != nil {
		return nil, err
	}
	defer func() { _ = os.Remove(s.path("server.json")) }()
	watch := kit.WatchExe()
	dir := s.workdir()
	if err := s.requireCard(dir); err != nil {
		return nil, err
	}
	cfg, err := loadConfig(s.git)
	if err != nil {
		return nil, err
	}
	listener, err := net.Listen("tcp", cfg.listen)
	if err != nil {
		return nil, kit.Errorf("listen", "没能听 %s：%v（换个端口：git config aigit-web.listen 127.0.0.1:<端口>）", cfg.listen, err)
	}
	defer func() { _ = listener.Close() }()
	var main struct {
		Last    int64   `json:"last_event"`
		Machine *string `json:"machine"`
	}
	// 仅启动时查询一次。后续由 hub 订阅事件，进入服务循环前收回子进程。
	startup := kit.Stream{Dir: dir}
	err = startup.Ask(object{"op": "main"}, &main)
	startup.Close()
	if err != nil {
		return nil, err
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	src := source{ctx, dir, s.git, cfg}
	hub := newHub(src, main.Last)
	addr := listener.Addr().String()
	token := newToken()
	handler := newHandler(hub, token, cancel)
	info["state"], info["addr"], info["url"] = "ready", addr, "http://"+addr+"/"
	info["cwd"], info["token"], info["daemon_exe"] = dir, token, watch.Fingerprint()
	if err := s.write("server.json", info); err != nil {
		return nil, err
	}
	kit.Log(kit.LevelInfo, "started", "在 http://"+addr+"/ 上")
	_, _ = fmt.Fprintf(os.Stderr, "aigit-web：在 http://%s/ 上，进程 %d\n", addr, os.Getpid())
	var tasks sync.WaitGroup
	tasks.Go(func() { hub.refresh(main.Machine) })
	tasks.Go(hub.watch)
	var upgrade bool
	tasks.Go(func() {
		defer func() { _ = listener.Close() }()
		defer cancel()
		tick := time.NewTicker(time.Second)
		defer tick.Stop()
		owner := os.Getenv("AIGIT_RUN_LOCK")
		for {
			select {
			case <-ctx.Done():
				return
			case <-tick.C:
				if owner != "" {
					if busy, err := kit.LockBusy(owner); err == nil && !busy {
						return
					}
				}
				if watch.Changed() {
					upgrade = true
					return
				}
			}
		}
	})
	slots := make(chan struct{}, 128)
	for {
		conn, err := listener.Accept()
		if err != nil {
			break
		}
		select {
		case slots <- struct{}{}:
			tasks.Go(func() { defer func() { <-slots; _ = conn.Close() }(); handler.handle(conn) })
		default:
			tasks.Go(func() { webkit.Busy(conn) })
		}
	}
	cancel()
	tasks.Wait()
	if upgrade {
		return watch, nil
	}
	return nil, nil
}
