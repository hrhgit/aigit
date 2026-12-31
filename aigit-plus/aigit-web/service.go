package main

import (
	"bufio"
	"crypto/rand"
	"encoding/hex"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"os"
	"path/filepath"
	"sync"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const startupWait = 15 * time.Second

type service struct {
	git *kit.Git
	dir string
}

func (s service) path(name string) string { return filepath.Join(s.dir, name) }

func (s service) running() (bool, error) { return kit.LockBusy(s.path("server.lock")) }

func (s service) workdir() string {
	dir := s.git.CommonDir
	if filepath.Base(dir) == ".git" {
		return filepath.Dir(dir)
	}
	return dir
}

func (s service) requireCard(dir string) error {
	program := s.git.Plugins().Find("card")
	if program == "" {
		return kit.Errorf("missing_dependency", "aigit-web 依赖插件 card，未找到 aigit-card；请先运行 aigit plugins install card 并运行 aigit card install")
	}
	cmd := kit.Command(dir, program, "status", "--json")
	kit.RemoveEnv(cmd, "AIGIT_HOOK", "AIGIT_NESTED", "AIGIT_IN_PLUGIN_STATUS", "AIGIT_LOCKS")
	data, err := cmd.Output()
	var result struct {
		Installed bool `json:"installed"`
	}
	if err != nil || kit.Decode(data, &result) != nil || !result.Installed {
		return kit.Errorf("missing_dependency", "aigit-web 依赖插件 card，但 card 尚未在当前仓库启用；请先运行 aigit card install")
	}
	return nil
}

func newToken() string {
	var buf [16]byte
	_, _ = rand.Read(buf[:])
	return hex.EncodeToString(buf[:])
}

// starting 和 ready 共用这几个字段。按锁判断是否运行，按 PID 排除重启时的旧文件。
type serverInfo struct {
	State   string         `json:"state" kit:"optional"`
	Nonce   string         `json:"nonce"`
	PID     int            `json:"pid"`
	Started int64          `json:"started"`
	Addr    string         `json:"addr" kit:"optional"`
	URL     string         `json:"url" kit:"optional"`
	Token   string         `json:"token" kit:"optional"`
	Exe     jsontext.Value `json:"daemon_exe" kit:"optional"`
}

func (s service) write(name string, value any) error {
	data, err := json.Marshal(value)
	if err != nil {
		return err
	}
	return kit.WriteAtomic(s.path(name), data)
}

func (s service) info() *serverInfo {
	data, err := os.ReadFile(s.path("server.json"))
	var info serverInfo
	if err != nil || kit.Decode(data, &info) != nil || !kit.ProcessAlive(info.PID) {
		return nil
	}
	return &info
}

func (i *serverInfo) ready() bool {
	if i == nil || i.State == "starting" || i.URL == "" {
		return false
	}
	_, err := netip.ParseAddrPort(i.Addr)
	return err == nil
}

func (i *serverInfo) call(stop bool) (object, error) {
	method, path, timeout := "GET", "/api/health", 2*time.Second
	if stop {
		method, path, timeout = "POST", "/api/stop", 3*time.Second
	}
	req, err := http.NewRequest(method, "http://"+i.Addr+path, nil)
	if err != nil {
		return nil, err
	}
	if stop {
		req.Header.Set(tokenHeader, i.Token)
	}
	req.Close = true
	// 和本机服务只往返一次，直接在同一条连接上读写，沿用原来的总时限。
	deadline := time.Now().Add(timeout)
	conn, err := net.DialTimeout("tcp", i.Addr, timeout)
	if err != nil {
		return nil, err
	}
	defer func() { _ = conn.Close() }()
	if err := conn.SetDeadline(deadline); err != nil {
		return nil, err
	}
	if err := req.Write(conn); err != nil {
		return nil, err
	}
	res, err := http.ReadResponse(bufio.NewReader(conn), req)
	if err != nil {
		return nil, err
	}
	defer func() { _ = res.Body.Close() }()
	if res.StatusCode != 200 {
		return nil, fmt.Errorf("回答 %d", res.StatusCode)
	}
	body, err := io.ReadAll(res.Body)
	if err != nil {
		return nil, err
	}
	return decodeObject(body)
}

func (s service) start(dir string, register bool) (object, error) {
	if err := s.requireCard(dir); err != nil {
		return nil, err
	}
	if _, err := loadConfig(s.git); err != nil {
		return nil, err
	}
	added := false
	if register {
		var err error
		added, err = s.git.Daemon("web", true)
		if err != nil {
			return nil, err
		}
	}
	r, err := s.startService()
	if err != nil && added {
		_, _ = s.git.Daemon("web", false)
	}
	return r, err
}

func (i *serverInfo) started(byUs bool) object {
	return object{"ok": true, "running": true, "started": byUs, "url": i.URL, "pid": i.PID}
}

func (s service) startService() (object, error) {
	// 已有人拿锁时等它真正能应答。只有占住锁后才能清理前次留下的地址。
	log := s.path("server.log")
	for deadline := time.Now().Add(startupWait); ; time.Sleep(50 * time.Millisecond) {
		lock, err := kit.TryLock(s.path("server.lock"))
		if err != nil {
			return nil, err
		}
		if lock != nil {
			_ = os.Remove(s.path("server.json"))
			_ = os.Remove(s.path("start-failed.json"))
			lock.Unlock()
			break
		}
		if info := s.info(); info.ready() {
			if h, err := info.call(false); err == nil && number(h["pid"]) == int64(info.PID) {
				return info.started(false), nil
			}
		}
		if time.Now().After(deadline) {
			return nil, kit.Errorf("timeout", "已在启动的服务 15 秒内没就绪，看 %s", log)
		}
	}
	exe, err := kit.InvokedExe()
	if err != nil {
		return nil, err
	}
	cwd, nonce := s.workdir(), newToken()
	pid, err := kit.SpawnDetached(exe, []string{"-C", cwd, "_serve", "--nonce", nonce}, cwd, log, "AIGIT_EXE="+kit.Command(cwd, "").Path)
	if err != nil {
		return nil, err
	}
	for deadline := time.Now().Add(startupWait); time.Now().Before(deadline); time.Sleep(50 * time.Millisecond) {
		if info := s.info(); info.ready() {
			if info.Nonce == nonce {
				return info.started(true), nil
			}
			if health, err := info.call(false); err == nil && number(health["pid"]) == int64(info.PID) {
				return info.started(false), nil
			}
		}
		data, err := os.ReadFile(s.path("start-failed.json"))
		if err != nil {
			continue
		}
		fail, err := decodeObject(data)
		if err != nil || fail["nonce"] != nonce {
			continue
		}
		code := str(fail["error"])
		switch code {
		case "already_running":
			continue
		case "listen", "not_local", "config", "aigit", "missing_dependency":
		default:
			code = "serve"
		}
		return nil, kit.Errorf(code, "%s", fail["message"])
	}
	return nil, kit.Errorf("timeout", "服务（进程 %d）15 秒内没起来，看 %s", pid, log)
}

func (s service) waitInfo(within time.Duration, needReady bool) (*serverInfo, bool, error) {
	for deadline := time.Now().Add(within); ; time.Sleep(25 * time.Millisecond) {
		running, err := s.running()
		if err != nil || !running {
			return nil, false, err
		}
		info := s.info()
		if info != nil && (!needReady || info.ready()) || time.Now().After(deadline) {
			return info, true, nil
		}
	}
}

func (s service) waitGone(within time.Duration) (bool, error) {
	for deadline := time.Now().Add(within); ; time.Sleep(50 * time.Millisecond) {
		running, err := s.running()
		if !running || err != nil || time.Now().After(deadline) {
			return !running, err
		}
	}
}

func (s service) stop() (object, error) {
	if _, err := s.git.Daemon("web", false); err != nil {
		return nil, err
	}
	info, running, err := s.waitInfo(500*time.Millisecond, true)
	if err != nil {
		return nil, err
	}
	out := object{"ok": true, "stopped": running, "running": false}
	if running {
		out["killed"] = false
	}
	if info.ready() {
		_, _ = info.call(true)
		gone, err := s.waitGone(5 * time.Second)
		if err != nil {
			return nil, err
		}
		running = !gone
	}
	if running {
		latest, busy, err := s.waitInfo(3*time.Second, false)
		if err != nil {
			return nil, err
		}
		if busy && latest != nil {
			if p, err := os.FindProcess(latest.PID); err == nil {
				out["killed"] = p.Kill() == nil
				_ = p.Release()
			}
		}
		if gone, err := s.waitGone(3 * time.Second); err != nil {
			return nil, err
		} else if !gone {
			var pid any
			if latest != nil {
				pid = latest.PID
			}
			return nil, kit.Errorf("stuck", "服务（进程 %v）停不下来", pid)
		}
	}
	if _, err := os.Stat(s.path("server.json")); err == nil {
		if lock, _ := kit.TryLock(s.path("server.lock")); lock != nil {
			_ = os.Remove(s.path("server.json"))
			lock.Unlock()
		}
	}
	return out, nil
}

func (s service) status() (object, error) {
	info, running, err := s.waitInfo(500*time.Millisecond, false)
	if err != nil {
		return nil, err
	}
	// 登记在 git 配置里，连接数由服务给出。两者互相独立。
	var health object
	var healthErr error
	var query sync.WaitGroup
	if info.ready() {
		query.Go(func() { health, healthErr = info.call(false) })
	}
	reg, err := s.git.CheckPoints("web", points, "aigit web install")
	query.Wait()
	if err != nil {
		return nil, err
	}
	out := object{
		"ok": true, "installed": reg.Complete, "registration": reg, "running": running,
		"starting": running && !info.ready(), "daemon_outdated": false,
		"daemon_verified": false, "url": nil, "pid": nil, "started": nil, "seq": nil,
		"clients": nil, "alarms": []object{}, "held": []object{},
	}
	if info == nil {
		return out, nil
	}
	out["pid"], out["started"] = info.PID, info.Started
	if !info.ready() {
		return out, nil
	}
	out["url"] = info.URL
	var fingerprint kit.ExeFingerprint
	if len(info.Exe) > 0 && kit.Decode(info.Exe, &fingerprint) == nil {
		out["daemon_verified"], out["daemon_outdated"] = fingerprint.CheckCurrent()
	}
	if healthErr == nil {
		out["seq"], out["clients"] = health["seq"], health["clients"]
	} else {
		out["alarms"] = []object{{"kind": "unreachable", "text": fmt.Sprintf("服务在跑（进程 %d），但问不通：%v", info.PID, healthErr), "since": time.Now().Unix()}}
	}
	return out, nil
}
