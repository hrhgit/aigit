package serve

import (
	"cmp"
	"crypto/sha256"
	"encoding/json/v2"
	"fmt"

	"maps"
	"os"

	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func controls() []Op {
	target := Param{"session", "string", "宿主/会话号"}
	adapter := Param{"host", "string", "宿主名"}
	model := Param{"model", "string", "模型名"}
	id := Param{"id", "string", "重发时使用同一个编号"}
	return []Op{
		{
			Name: "start", About: "启动或续开会话", Run: once(start), Inside: true, Writes: true, Args: []string{"host"},
			Params: []Param{
				adapter, target, {"resume", "string", "宿主自己的会话号"},
				{"dir", "string", "工作目录"}, model, {"effort", "string", "思考强度"},
				{"prompt", "string", "首条消息"},
				{"unattended", "bool", "无人值守"},
				{"tags", "json", "会话标签"},
				{"log", "string", "把输出追加到指定日志"}, {"env", "json", "只传给这次启动的环境变量"}, {"lock", "string", "运行期间独占的文件路径"},
				{"speed", "string", "standard 或 fast"},
				{"dry-run", "bool", "只看启动命令"}, id,
			},
		},
		{
			Name: "join", About: "等指定的启动结束，返回退出码", Run: waitSession, Args: []string{"session"}, Params: []Param{target, {"run", "string", "启动返回的编号"}},
		}, {
			Name: "stop", About: "停下这一轮，或结束会话", Run: once(stopSession), Inside: true, Writes: true, Args: []string{"session"},
			Params: []Param{target, {"end", "bool", "结束会话"}, id},
		},
		{
			Name: "tag", About: "修改会话标签", Run: once(tag), Inside: true, Writes: true, Args: []string{"session"},
			Params: []Param{target, {"set", "json", "标签对象，值为 null 删除"}, id},
		},
		{Name: "whoami", About: "当前命令所属的会话", Local: whoami},
		{
			Name: "models", About: "列出模型和思考强度", Local: models, Inside: true, Args: []string{"host"},
			Params: []Param{adapter},
		},
		{
			Name: "quota", About: "当前可用额度", Local: quota, Inside: true, Args: []string{"host"},
			Params: []Param{adapter, model},
		},
		{
			Name: "recent", About: "读宿主的会话记录", Run: recent, Inside: true, Args: []string{"session"},
			Params: []Param{target, {"last", "int", "最近几条，默认 20"}},
		},
		{
			Name: "stop-reason", About: "指定一轮的停止原因", Run: reason, Inside: true, Args: []string{"session"},
			Params: []Param{target, {"turn", "string", "回合号"},
				{"start", "int", "开始时间，Unix 秒"}},
		},
		{
			Name: "turns", About: "查请求原话、起止和结果", Run: turns, Inside: true, Args: []string{"session"},
			Params: []Param{
				target, {"agent", "string", "只查这个宿主/会话号"},
				{"dir", "string", "只查这个工作目录"},
				{"since", "int", "此时还没结束的请求，Unix 秒"},
				{"last", "int", "只列最近几轮"},
			},
		},
		{
			Name: "files", About: "会话读写过的文件", Run: files, Inside: true, Args: []string{"session"},
			Params: []Param{target, {"all", "bool", "包括已结束会话"},
				{"since", "int", "从这个事件编号之后查"}, matchParam,
				{"turn", "string", "只看这一轮"}, {"path", "string", "只看这些路径"}, {"wrote", "bool", "只看写过的文件"}},
		},
		{
			Name: "tasks", About: "还在跑的工具和后台任务", Run: tasks, Inside: true, Args: []string{"session"},
			Params: []Param{target},
		},
	}
}

// 先留下意图。服务在宿主启动后、收到会话号前消失，也不能再开一个。
func once(do func(*Call) (any, error)) func(*Call) (any, error) {
	return func(c *Call) (any, error) {
		if c.req.Op == "start" && c.Args["dry-run"] == true {
			return do(c)
		}
		id, _ := c.Args["id"].(string)
		id = cmp.Or(id, c.req.ID)
		folder := c.s.home.Path("actions")
		if err := os.MkdirAll(folder, 0700); err != nil {
			return nil, err
		}
		path := filepath.Join(folder, fmt.Sprintf("%x", sha256.Sum256([]byte(c.who+"\x00"+c.req.Op+"\x00"+id))))
		// 排队时没有启动意图。重启后已启动的直接读回执，不占第二个位置。
		if c.req.Op == "start" && c.who != "" {
			if _, err := os.Stat(path); os.IsNotExist(err) {
				if err := c.reserveStart(); err != nil {
					return nil, err
				}
				defer func() {
					if c.slot != nil {
						<-c.slot
					}
				}()
			}
		}
		f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
		if os.IsExist(err) {
			raw, err := os.ReadFile(path)
			if err != nil {
				return nil, err
			}
			if len(raw) == 0 {
				return nil, kit.Errorf("pending", "这次操作已受理，结果还未知")
			}
			if c.flowCtx != nil {
				var saved wire.Reply
				if err := json.Unmarshal(raw, &saved); err != nil {
					return nil, err
				}
				if !saved.OK {
					return nil, kit.Errorf(saved.Error, "%s", saved.Message)
				}
				raw = saved.Data
			}
			var data any
			err = json.Unmarshal(raw, &data)
			return data, err
		}
		if err != nil {
			return nil, err
		}
		_ = f.Close()
		result, err := do(c)
		if c.flowCtx != nil {
			die("flow." + c.req.Op + ".issued")
			raw, encodeErr := json.Marshal(answer(result, err))
			if encodeErr == nil {
				encodeErr = kit.WriteFileAtomic(path, raw, true)
			}
			if encodeErr != nil {
				return nil, kit.Errorf("unsure", "操作结果保存失败：%v", encodeErr)
			}
			return result, err
		}
		if err != nil {
			_ = os.Remove(path)
			return nil, err
		}
		raw, err := json.Marshal(result)
		if err != nil {
			return nil, err
		}
		return result, kit.WriteFileAtomic(path, raw, true)
	}
}

// 每个仓库只限制从脚本发起的启动。名额跟着宿主进程，服务重启时由会话表恢复。
func (s *Service) startSlots(repo string) chan struct{} {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.slots == nil {
		s.slots = map[string]chan struct{}{}
	}
	if s.slots[repo] == nil {
		s.slots[repo] = make(chan struct{}, 4)
	}
	return s.slots[repo]
}

func (c *Call) reserveStart() error {
	r, err := c.repo()
	if err != nil {
		return err
	}
	c.startRepo = r.common
	slots := c.s.startSlots(r.common)
	ctx := c.flowCtx
	if ctx == nil {
		ctx = c.s.ctx
	}
	select {
	case slots <- struct{}{}:
		c.slot = slots
		if ctx.Err() != nil {
			<-slots
			c.slot = nil
			return ctx.Err()
		}
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

func (e *entry) releaseSlot() {
	if e.slot != nil {
		<-e.slot
		e.slot = nil
	}
	e.st.StartedBy, e.st.StartRepo = "", ""
}

func validID(id string) bool {
	return id != "" && id != "." && id != ".." && !strings.ContainsAny(id, `/\*?[]`)
}

func start(c *Call) (any, error) {
	var a host.Launch
	if err := c.decode(&a); err != nil {
		return nil, err
	}
	if a.Resume != "" {
		if a.Session != "" {
			return nil, kit.Errorf("usage", "只写一个会话号")
		}
		a.Session = a.Resume
	}
	if h, id, ok := strings.Cut(a.Session, "/"); ok {
		if a.Host != "" && a.Host != h || id == "" {
			return nil, kit.Errorf("usage", "宿主和会话号不符")
		}
		a.Host, a.Session = h, id
	}
	adapter, ok := adapterAt(c.req.Cwd, a.Host).(host.Controller)
	if !ok {
		return nil, kit.Errorf("unsupported", "没有宿主 %s", a.Host)
	}
	if a.Speed != "" && (!a.Unattended || !slices.Contains([]string{"standard", "fast"}, a.Speed)) {
		return nil, kit.Errorf("usage", "无人值守速度只能是 standard 或 fast")
	}
	if a.Speed != "" {
		if _, ok := adapter.(host.Speed); !ok {
			return nil, kit.Errorf("unsupported", "这家不能指定速度")
		}
	}
	if a.Session != "" {
		if !validID(a.Session) {
			return nil, kit.Errorf("usage", "会话号不对")
		}
		e := c.s.session(a.Host + "/" + a.Session)
		if !e.opening.TryLock() {
			return nil, kit.Errorf("busy", "正在续开")
		}
		defer e.opening.Unlock()
		v := e.look()
		if v.phase == session.Busy || v.phase == session.Waiting || v.phase == session.Idle && v.target.PID != 0 {
			return nil, kit.Errorf("busy", "会话仍在运行")
		}
		a.Dir = cmp.Or(a.Dir, v.place.Dir)
	}
	if !filepath.IsAbs(a.Dir) {
		a.Dir = filepath.Join(c.req.Cwd, a.Dir)
	}
	place, ok := locate(a.Dir)
	if !ok {
		return nil, kit.Errorf("no_repo", "请在接入的目录启动")
	}
	if strings.TrimSpace(a.Prompt) == "" && (!a.DryRun || a.Unattended) {
		return nil, kit.Errorf("usage", "后台启动需要 --prompt")
	}
	return c.launch(adapter, a, place)
}

func (c *Call) launch(adapter host.Controller, a host.Launch, place session.Place) (any, error) {
	s := c.s
	cmd, cleanup, err := adapter.Plan(a)
	if err != nil {
		return nil, err
	}
	if cleanup != nil {
		defer func() {
			if cleanup != nil {
				cleanup()
			}
		}()
	}
	if a.DryRun {
		return map[string]any{"agent": a.Host, "dir": a.Dir, "plan": map[string]any{"program": cmd.Path, "args": cmd.Args[1:]}}, nil
	}
	if starter, ok := adapter.(host.Starter); ok {
		starter.Prepare(cmd)
	}
	kit.RemoveEnv(cmd, "AIGIT_AGENT")
	for key, value := range a.Env {
		if key == "" || strings.Contains(key, "=") {
			return nil, kit.Errorf("usage", "环境变量名无效")
		}
		cmd.Env = append(cmd.Env, key+"="+value)
	}
	var lock *kit.FileLock
	if a.Lock != "" {
		if !filepath.IsAbs(a.Lock) {
			return nil, kit.Errorf("usage", "运行锁需要绝对路径")
		}
		lock, err = kit.TryLock(a.Lock)
		if err != nil {
			return nil, err
		}
		if lock == nil {
			return nil, kit.Errorf("busy", "同一任务仍在运行")
		}
		lock.Share(cmd)
		defer func() {
			if lock != nil {
				lock.Unlock()
			}
		}()
	}

	var log *os.File
	if a.Log != "" {
		if !filepath.IsAbs(a.Log) {
			return nil, kit.Errorf("usage", "日志需要绝对路径")
		}
		log, err = os.OpenFile(a.Log, os.O_APPEND|os.O_WRONLY, 0600)
	} else {
		log, err = os.CreateTemp(string(s.home), "start-*.log")
	}
	if err != nil {
		return nil, err
	}
	defer func() { _ = log.Close() }()
	cmd.Stderr = log
	began := time.Now().UnixMilli()
	group, id, result, err := startHost(cmd, a.Host, a.Speed)
	if err != nil {
		if a.Log == "" {
			_ = os.Remove(log.Name())
		}
		return nil, err
	}
	if !validID(id) || a.Session != "" && a.Session != id {
		_ = group.Finish(0)
		group.Close()
		if code := <-result; code != "" {
			return nil, kit.Errorf(code, "宿主拒绝启动，见 %s", log.Name())
		}
		return nil, kit.Errorf("start_failed", "宿主没有给出预期的会话号，见 %s", log.Name())
	}
	name := a.Host + "/" + id
	e := s.session(name)
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.child != nil {
		_ = group.Finish(0)
		group.Close()
		return nil, kit.Errorf("busy", "会话仍在运行")
	}
	st := e.st
	st.Managed = true
	st.Run, st.Exit, st.LaunchError = c.req.ID, nil, ""
	st.StartedBy, st.StartRepo = c.who, c.startRepo
	st.PID = group.PID()
	if st.Tags == nil {
		st.Tags = map[string]string{}
	}
	maps.Copy(st.Tags, a.Tags)
	var events []*event.Event
	if st.Last < began || st.Phase == session.Ended || st.Turn == nil {
		r := &host.Report{PID: group.PID(), Big: event.Big{Prompt: &a.Prompt}, Events: []*event.Event{{Type: event.TurnStart, Data: event.Asked{By: event.ByUser}, Inferred: true}}}
		if a.Model != "" {
			r.Model = &a.Model
		}
		events = st.Hook(wire.NewID(), began, place, r, false)
		st.Launching = true
	}
	if err = s.save(st, events); err != nil {
		st.StartedBy, st.StartRepo = "", ""
		_ = group.Finish(0)
		group.Close()
		return nil, err
	}
	child := &running{lock: lock, result: result, adapter: adapter, started: began, target: host.Target{Session: id, Dir: a.Dir, Address: maps.Clone(st.Address)}, group: group, done: make(chan struct{})}
	e.slot, c.slot = c.slot, nil
	lock = nil
	e.child = child
	if a.Log == "" {
		child.tempLog = log.Name()
	}
	go s.waitChild(e, child, cleanup)
	cleanup = nil
	return map[string]any{"session": name, "run": st.Run, "pid": group.PID(), "dir": a.Dir, "log": log.Name()}, nil
}

type running struct {
	tempLog string
	lock    *kit.FileLock
	result  <-chan string

	adapter host.Controller
	target  host.Target
	started int64
	group   *kit.ProcessGroup
	done    chan struct{}
	stop    bool
	end     bool
	err     error
}

func (s *Service) waitChild(e *entry, child *running, cleanup func()) {
	state, err := child.group.Wait()
	code := <-child.result
	if child.lock != nil {
		defer child.lock.Unlock()
	}
	if cleanup != nil {
		cleanup()
	}
	var reply *string
	if err == nil && state.Success() {
		// 没装 hook 时，向宿主核对最后一条。续开失败或仅有之前的回答不能算本轮回复。
		if tail, readErr := child.adapter.Recent(child.target, 1); readErr == nil && len(tail) == 1 && tail[0].Who == "agent" && tail[0].At >= child.started/1000 {
			reply = &tail[0].Text
		}
		if child.tempLog != "" {
			_ = os.Remove(child.tempLog)
		}
	}
	e.mu.Lock()
	defer e.mu.Unlock()
	defer close(child.done)
	child.group.Close()
	e.child = nil
	st := e.st
	st.PID = 0
	st.LaunchError = code
	if state != nil {
		st.Exit = event.Ptr(state.ExitCode())
	}
	st.Launching = false
	now := time.Now().UnixMilli()
	var events []*event.Event
	if st.Phase != session.Ended && st.Turn != nil {
		outcome := event.Normal
		var why *string
		if child.stop {
			outcome = event.Unknown
			why = event.Ptr("interrupt")
		} else if err != nil || !state.Success() {
			outcome = event.Failed
		}
		id := wire.NewID()
		r := &host.Report{Big: event.Big{Reply: reply}, Halted: child.stop, Events: []*event.Event{{Type: event.TurnEnd, Data: event.Turned{Outcome: outcome, Reason: why}, Inferred: true}}}
		events = st.Hook(id, now, st.Place, r, false)
		if len(events) > 0 {
			events = append(events, st.After(id, now, events[len(events)-1], session.Verdict{})...)
		}
	}
	if (!child.stop || child.end) && st.Phase != session.Ended {
		events = append(events, st.Gone(wire.NewID(), now)...)
	}
	e.releaseSlot()
	child.err = s.save(st, events)
}

func stopSession(c *Call) (any, error) {
	name, _ := c.Args["session"].(string)
	e := c.s.known(name)
	if e == nil {
		return nil, kit.Errorf("no_session", "找不到会话 %s", name)
	}
	end := c.Args["end"] == true
	result := map[string]any{"session": name, "end": end}
	e.mu.Lock()
	child := e.child
	if child == nil {
		defer e.mu.Unlock()
		if end && e.st.Phase == session.Idle && e.st.PID == 0 && e.st.Managed {
			return result, c.s.save(e.st, e.st.Gone(wire.NewID(), time.Now().UnixMilli()))
		}
		return nil, kit.Errorf("unsupported", "没有可控制的启动进程")
	}
	select {
	case <-child.group.Done():
		e.mu.Unlock()
		<-child.done
		return nil, kit.Errorf("ended", "进程已经退出")
	default:
	}
	child.stop = true
	child.end = child.end || end
	err := child.group.Finish(0)
	e.mu.Unlock()
	if err != nil {
		return nil, err
	}
	<-child.done
	return result, child.err
}

func tag(c *Call) (any, error) {
	var a struct {
		Session string             `json:"session"`
		Set     map[string]*string `json:"set"`
		ID      string             `json:"id"`
	}
	if err := c.decode(&a); err != nil {
		return nil, err
	}
	e := c.s.known(a.Session)
	if e == nil {
		return nil, kit.Errorf("no_session", "找不到会话")
	}
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.st.Tags == nil {
		e.st.Tags = map[string]string{}
	}
	for k, v := range a.Set {
		if v == nil {
			delete(e.st.Tags, k)
		} else {
			e.st.Tags[k] = *v
		}
	}
	return map[string]any{"session": a.Session, "tags": maps.Clone(e.st.Tags)}, c.s.saveSession(e.st)
}

// 等待者可以在宿主退出后才来，也可能遇到同号会话已经续开的情况。
func waitSession(c *Call) (any, error) {
	name, _ := c.Args["session"].(string)
	run, _ := c.Args["run"].(string)
	e := c.s.known(name)
	if e == nil || run == "" {
		return nil, kit.Errorf("usage", "需要会话地址和启动编号")
	}
	e.mu.Lock()
	if e.st.Run == run && e.child != nil {
		done := e.child.done
		e.mu.Unlock()
		<-done
		e.mu.Lock()
	}
	defer e.mu.Unlock()
	if e.st.Run != run || e.st.Exit == nil {
		return nil, kit.Errorf("unknown", "没有这次启动的退出记录")
	}
	return map[string]any{"session": name, "run": run, "exit": *e.st.Exit, "error_code": e.st.LaunchError}, nil
}
