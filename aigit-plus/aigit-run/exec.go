package main

import (
	"cmp"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"
	"unicode"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 限时到了用这个退出码，和 timeout(1) 一样。
const timedOut = 124

// run 是一次 aigit run。一条命令一个进程组、一个临时目录，收拾时只碰这两样。
type run struct {
	argv      []string
	requested []string // 当初要求的，别的插件可能换过 argv
	source    string
	byPlugin  bool // 用 --as 调用的
	needs     []string
	full      *string
	json      bool
	result    string   // 结果另写进这个文件
	env       []string // 命令的整份环境。空的是用自己的，去掉调用者留下的
	timeout   time.Duration
	submitted uint64

	place   place
	asked   *listeners
	signals chan os.Signal
	entry   *entry // 找不到用户目录时是空的，不排队直接跑
}

// ending 是 --json 和 --result 的回答。字段只加不改。
type ending struct {
	OK       bool    `json:"ok"`
	Passed   *bool   `json:"passed"`
	ExitCode *int    `json:"exit_code"` // 没跑或者超时了没有
	Signal   *int    `json:"signal"`    // 命令被这个信号结束，这时 exit_code 是 128 加它
	TimedOut bool    `json:"timed_out"`
	RunMS    *uint64 `json:"run_ms"` // 从启动到退出，不含排队
	Changed  *change `json:"changed,omitzero"`
}

func (r *run) start(app *kit.App) (int, error) {
	dir, err := app.Dir()
	if err != nil {
		return 0, err
	}
	if _, err := os.Stat(dir); err != nil {
		return 0, err
	}
	r.place = placeOf(dir)
	r.place.env = r.env
	// 认会话要另起进程，和问登记的插件同时做。
	agent := make(chan *string, 1)
	go func() { agent <- r.agent() }()

	r.asked = r.listeners()
	changed := r.asked.queued()
	if changed != nil {
		if changed.Do == doSkip {
			app.Say(&ending{OK: true, Changed: changed}, changed.said())
			return 0, r.tell(&ending{OK: true, Changed: changed})
		}
		if said := changed.said(); said != "" {
			complain("%s", said)
		}
		r.argv = changed.Command
	}

	r.signals = make(chan os.Signal, 4)
	signal.Notify(r.signals, os.Interrupt, syscall.SIGTERM, syscall.SIGHUP)
	stopped, err := r.enter(<-agent)
	var end *ending
	if err == nil && stopped == 0 {
		end, stopped, err = r.execute()
	}
	if err != nil {
		return 0, err
	}
	if stopped != 0 {
		r.tellFailed(kit.Errorf("interrupted", "收到中断信号 %d", stopped))
		return 128 + int(stopped), nil
	}
	end.Changed = changed
	if err := r.tell(end); err != nil {
		return 0, err
	}
	if r.json {
		app.Say(end, "")
	}
	if end.TimedOut {
		return timedOut, nil
	}
	return *end.ExitCode, nil
}

// tell 把结果写进 --result 给的文件。
func (r *run) tell(answer any) error {
	if r.result == "" {
		return nil
	}
	data, err := json.Marshal(answer)
	if err != nil {
		return err
	}
	return os.WriteFile(r.result, data, 0o600)
}

// tellFailed 写不下只记日志，这时叫它的程序多半已经没了。
func (r *run) tellFailed(err error) {
	e := kit.AsError(err)
	if err := r.tell(map[string]any{"ok": false, "error": e.Code, "message": e.Message}); err != nil {
		kit.Log(kit.LevelWarn, "result", "没能写下结果："+err.Error())
	}
}

// readEnv 读 env -0 的写法。
func readEnv(from io.Reader) ([]string, error) {
	data, err := io.ReadAll(from)
	if err != nil {
		return nil, err
	}
	env := strings.Split(strings.TrimSuffix(string(data), "\x00"), "\x00")
	for _, pair := range env {
		if !strings.Contains(pair, "=") {
			return nil, kit.Errorf("env", "--env-stdin 要的是用 NUL 隔开的 名字=值")
		}
	}
	return env, nil
}

// agent 是谁让跑的。嵌套的沿用外层那一项的。插件用 --as 调用时可能带着别的会话的环境，
// 只认它写明的 AIGIT_AGENT。
func (r *run) agent() *string {
	if r.byPlugin {
		if agent := os.Getenv("AIGIT_AGENT"); strings.TrimSpace(agent) != "" {
			return &agent
		}
		return nil
	}
	if os.Getenv(parentEnv) != "" {
		return nil
	}
	return kit.CurrentAgent(r.place.dir)
}

func (r *run) resources() []string {
	var names []string
	// 换来的命令认不出目录时，照原来那条占。
	if name := cmp.Or(r.writes(r.argv), r.writes(r.requested)); name != "" {
		names = append(names, name)
	}
	for _, name := range r.needs {
		names = append(names, named(name))
	}
	return names
}

func (r *run) writes(argv []string) string {
	if script, ok := shellScript(argv); r.byPlugin && ok {
		return r.place.scriptWrites(script)
	}
	return r.place.writes(argv)
}

func (r *run) enter(agent *string) (syscall.Signal, error) {
	r.asked.notice.Agent = agent
	key, resources := r.place.commandKey(r.source, r.argv), r.resources()
	r.asked.notice.CommandKey, r.asked.notice.Resources = &key, resources
	home := stateDir()
	if home == "" {
		return 0, nil
	}
	entry, stopped, err := enter(home, job{
		Directory: r.place.dir, Source: r.source, Requested: showArgs(r.argv), Agent: agent,
		SubmittedAtMS: cmp.Or(r.submitted, r.asked.at), EstimatedMS: estimate(home, key), CommandKey: key,
		Resources: resources,
	}, r.signals)
	if err != nil {
		return 0, err
	}
	if stopped != 0 {
		r.record(entry, nil)
		return stopped, nil
	}
	r.entry = entry
	return 0, nil
}

func (r *run) record(e *entry, ran *time.Duration) {
	s := sample{
		CommandKey: e.job.CommandKey, Source: e.job.Source, Program: filepath.Base(r.argv[0]), Agent: e.job.Agent,
		SubmittedAtMS: e.job.SubmittedAtMS, StartedAtMS: e.job.StartedAtMS, FinishedAtMS: kit.NowMS(),
		WaitMS: e.job.WaitMS, EstimatedMS: e.job.EstimatedMS,
	}
	if ran != nil {
		ms := uint64(max(1, ran.Milliseconds())) // 再快也算跑过一次
		s.RunMS = &ms
	}
	if err := record(e.home, s); err != nil {
		warn("history", "没能记下这次用时：%v", err)
	}
}

// execute 轮到以后跑命令。返回时进程、临时目录、目录占位和队列位置都已经放开。
func (r *run) execute() (end *ending, stopped syscall.Signal, err error) {
	var ran *time.Duration
	if r.entry != nil {
		// 先让出位置再写历史，后面的不用等它。
		defer func() {
			r.entry.leave()
			r.record(r.entry, ran)
		}()
	}
	// 放在仓库外面。在仓库里的话，命令会把外层仓库当成自己的。
	scratch, err := os.MkdirTemp("", "air-")
	if err != nil {
		return nil, 0, err
	}
	defer func() { err = errors.Join(err, os.RemoveAll(scratch)) }()
	hold, err := takeHold(r.place, scratch)
	if err != nil {
		return nil, 0, err
	}
	defer hold.release()
	r.asked.starting()
	hold.renewIfDue()
	select {
	case sig := <-r.signals:
		return nil, number(sig), nil
	default:
	}

	child, err := r.spawn(scratch)
	if err != nil {
		return nil, 0, err
	}
	defer child.Close()
	started := time.Now()
	state, stopped, err := r.wait(child, hold, started, scratch)
	elapsed := time.Since(started)
	// 退出码已经是命令自己的，再收掉它留在后台的进程，然后才能删临时目录。
	if err := errors.Join(err, child.Finish(stopGrace)); err != nil {
		return nil, 0, err
	}
	if stopped == 0 {
		select {
		case sig := <-r.signals:
			stopped = number(sig)
		default:
		}
	}
	if stopped != 0 {
		return nil, stopped, nil
	}
	if state == nil {
		return &ending{OK: true, Passed: new(false), TimedOut: true, RunMS: new(uint64(elapsed.Milliseconds()))}, 0, nil
	}
	code := kit.ExitCode(state)
	// 找不到程序和被信号打断的不算跑完一次。
	if state.ExitCode() >= 0 && code != 126 && code != 127 {
		ran = &elapsed
	}
	hold.renewIfDue()
	r.asked.finished(code, elapsed)
	end = &ending{OK: true, Passed: new(code == 0), ExitCode: &code, RunMS: new(uint64(elapsed.Milliseconds()))}
	if state.ExitCode() < 0 {
		end.Signal = new(code - 128)
	}
	return end, 0, nil
}

func (r *run) spawn(scratch string) (*kit.ProcessGroup, error) {
	cmd := exec.Command(r.argv[0], r.argv[1:]...)
	if r.env != nil {
		cmd = exec.Command(r.place.program(r.argv[0]), r.argv[1:]...)
		cmd.Env = r.env
	} else {
		kit.IsolateEnv(cmd)
	}
	cmd.Dir, cmd.Stdout, cmd.Stderr = r.place.dir, os.Stdout, os.Stderr
	if r.json {
		cmd.Stdout = os.Stderr
	}
	kit.RemoveEnv(cmd, parentEnv)
	cmd.Env = append(cmd.Env, "TMPDIR="+scratch, "TMP="+scratch, "TEMP="+scratch)
	if r.entry != nil {
		cmd.Env = append(cmd.Env, parentEnv+"="+r.entry.job.ID)
		r.entry.held.Share(cmd)
	}
	child, err := kit.StartOwned(cmd)
	if err != nil {
		return nil, kit.Errorf("exec", "无法启动命令：%v", err)
	}
	return child, nil
}

// wait 等命令退出，期间续占位、调优先级。到了限时两样都是空的。
func (r *run) wait(child *kit.ProcessGroup, hold *hold, started time.Time, scratch string) (*os.ProcessState, syscall.Signal, error) {
	if e := r.entry; e != nil {
		now := kit.NowMS()
		e.job.StartedAtMS = &now
		e.job.Command = &execution{Directory: r.place.dir, Command: showArgs(r.argv), PID: child.PID(), Scratch: scratch}
		if err := e.save(); err != nil {
			return nil, 0, err
		}
	}
	nice := kit.Nice()
	tick := time.NewTicker(pollQueue)
	defer tick.Stop()
	var expired <-chan time.Time
	if r.timeout > 0 {
		expired = time.After(r.timeout - time.Since(started))
	}
	for {
		select {
		case <-child.Done():
			state, err := child.Wait()
			return state, 0, err
		case sig := <-r.signals:
			return nil, number(sig), nil
		case <-expired:
			return nil, 0, nil
		case <-tick.C:
			hold.renewIfDue()
			// 嵌套的命令自成一组，外层降了它要跟着降。
			if want := max(niceAfter(time.Since(started)), kit.Nice()); want > nice && kit.LowerGroup(child.PID(), want) {
				nice = want
			}
		}
	}
}

// showArgs 把命令写成一行给人看。
func showArgs(argv []string) string {
	words := make([]string, len(argv))
	for i, arg := range argv {
		words[i] = arg
		if arg == "" || strings.ContainsFunc(arg, unicode.IsSpace) {
			words[i] = fmt.Sprintf("%q", arg)
		}
	}
	return strings.Join(words, " ")
}

func complain(format string, args ...any) { _, _ = fmt.Fprintf(os.Stderr, format+"\n", args...) }

// warn 说一声，也记进日志，命令照常跑。
func warn(code, format string, args ...any) {
	text := fmt.Sprintf(format, args...)
	complain("aigit-run：%s", text)
	kit.Log(kit.LevelWarn, code, text)
}
