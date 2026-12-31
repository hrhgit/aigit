package main

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"runtime"
	"strings"
	"syscall"
	"time"
	"unicode"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// run 是一次 aigit run。一条命令一个进程组、一个临时目录，收拾时只碰这两样。
type run struct {
	argv     []string
	source   string
	byPlugin bool // 用 --as 调用的
	needs    []string
	full     *string
	json     bool

	place   place
	asked   *listeners
	signals chan os.Signal
	entry   *entry // 找不到用户目录时是空的，不排队直接跑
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
	// 认会话要另起进程，和问登记的插件同时做。
	agent := make(chan *string, 1)
	go func() { agent <- r.agent() }()

	r.asked = r.listeners()
	changed := r.asked.queued()
	if changed != nil {
		complain("%s", changed.said())
		if changed.Do == doSkip {
			if r.json {
				app.Say(map[string]any{"ok": true, "passed": nil, "exit_code": nil, "changed": changed}, "")
			}
			return 0, nil
		}
		r.argv = changed.Command
	}

	r.signals = make(chan os.Signal, 4)
	signal.Notify(r.signals, os.Interrupt, syscall.SIGTERM, syscall.SIGHUP)
	stopped, err := r.enter(<-agent)
	if err != nil {
		return 0, err
	}
	if stopped != 0 {
		return 128 + int(stopped), nil
	}
	code, stopped, err := r.execute()
	if err != nil {
		return 0, err
	}
	if stopped != 0 {
		return 128 + int(stopped), nil
	}
	if r.json {
		said := map[string]any{"ok": true, "passed": code == 0, "exit_code": code}
		if changed != nil {
			said["changed"] = changed
		}
		app.Say(said, "")
	}
	return code, nil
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
	script, isScript := shellScript(r.argv)
	if r.byPlugin && isScript {
		names = append(names, r.place.scriptWrites(script))
	} else if name := r.place.writes(r.argv); name != "" {
		names = append(names, name)
	}
	for _, name := range r.needs {
		names = append(names, named(name))
	}
	return names
}

func (r *run) enter(agent *string) (syscall.Signal, error) {
	home := stateDir()
	if home == "" {
		return 0, nil
	}
	key := r.place.commandKey(r.source, r.argv)
	entry, stopped, err := enter(home, job{
		Directory: r.place.dir, Source: r.source, Requested: showArgs(r.argv), Agent: agent,
		SubmittedAtMS: r.asked.at, EstimatedMS: estimate(home, key), CommandKey: key,
		Resources: r.resources(),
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
func (r *run) execute() (code int, stopped syscall.Signal, err error) {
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
		return 0, 0, err
	}
	defer func() { err = errors.Join(err, os.RemoveAll(scratch)) }()
	hold, err := takeHold(r.place, scratch)
	if err != nil {
		return 0, 0, err
	}
	defer hold.release()
	r.asked.starting()
	hold.renewIfDue()
	select {
	case sig := <-r.signals:
		return 0, number(sig), nil
	default:
	}

	child, err := r.spawn(scratch)
	if err != nil {
		return 0, 0, err
	}
	defer child.Close()
	started := time.Now()
	state, stopped, err := r.wait(child, hold, started, scratch)
	elapsed := time.Since(started)
	// 退出码已经是命令自己的，再收掉它留在后台的进程，然后才能删临时目录。
	if err := errors.Join(err, child.Finish(stopGrace)); err != nil {
		return 0, 0, err
	}
	if stopped == 0 {
		select {
		case sig := <-r.signals:
			stopped = number(sig)
		default:
		}
	}
	if stopped != 0 {
		return 0, stopped, nil
	}
	code = kit.ExitCode(state)
	// 找不到程序和被信号打断的不算跑完一次。
	if state.ExitCode() >= 0 && code != 126 && code != 127 {
		ran = &elapsed
	}
	hold.renewIfDue()
	r.asked.finished(code, elapsed)
	return code, 0, nil
}

func (r *run) spawn(scratch string) (*kit.ProcessGroup, error) {
	cmd := exec.Command(r.argv[0], r.argv[1:]...)
	if runtime.GOOS == "darwin" && os.Getenv(parentEnv) == "" && len(r.argv) > 1 &&
		(r.argv[0] == "cargo-nextest" || r.argv[0] == "cargo" && (r.argv[1] == "test" || r.argv[1] == "nextest")) {
		if info, err := os.Stat(filepath.Join(r.place.dir, ".aigit/warm")); err == nil && info.Mode().IsRegular() {
			cmd = exec.Command("sh", append([]string{".aigit/warm"}, r.argv...)...)
		}
	}
	cmd.Dir, cmd.Stdout, cmd.Stderr = r.place.dir, os.Stdout, os.Stderr
	if r.json {
		cmd.Stdout = os.Stderr
	}
	kit.IsolateEnv(cmd)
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

// wait 等命令退出，期间续占位、调优先级。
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
	for {
		select {
		case <-child.Done():
			state, err := child.Wait()
			return state, 0, err
		case sig := <-r.signals:
			return nil, number(sig), nil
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
