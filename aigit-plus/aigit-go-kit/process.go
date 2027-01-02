package kit

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"time"
)

// RemoveEnv 只改即将启动的命令，不影响并行执行的其他卡。
func RemoveEnv(cmd *exec.Cmd, names ...string) {
	cmd.Env = slices.DeleteFunc(cmd.Environ(), func(pair string) bool {
		name, _, _ := strings.Cut(pair, "=")
		return slices.Contains(names, name)
	})
}

var hookVars = []string{"AIGIT_DIR", "AIGIT_HOOK", "AIGIT_NESTED", "AIGIT_IN_PLUGIN_STATUS", "AIGIT_LOCKS"}

// SpawnDetached 启动独立的后台进程，不继承调用方的管道和 hook 上下文。
func SpawnDetached(program string, args []string, dir, log string, env ...string) (int, error) {
	if err := os.MkdirAll(filepath.Dir(log), 0o777); err != nil {
		return 0, err
	}
	trimLog(log)
	out, err := os.OpenFile(log, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o666)
	if err != nil {
		return 0, err
	}
	defer func() { _ = out.Close() }()
	cmd := Command(dir, program, args...)
	RemoveEnv(cmd, hookVars...)
	cmd.Env = append(cmd.Env, env...)
	cmd.Stdout, cmd.Stderr = out, out
	detach(cmd)
	if err := cmd.Start(); err != nil {
		return 0, SystemError(err)
	}
	go func() { _ = cmd.Wait() }()
	return cmd.Process.Pid, nil
}

// 和 Rust 的 trim_log_if_large 一样原地保留末尾半 MiB，从下一整行开始。
func trimLog(path string) {
	const keep = 512 * 1024
	info, err := os.Stat(path)
	if err != nil || info.Size() <= 1<<20 {
		return
	}
	f, err := os.OpenFile(path, os.O_RDWR, 0)
	if err != nil {
		return
	}
	defer func() { _ = f.Close() }()
	tail, err := io.ReadAll(io.NewSectionReader(f, info.Size()-keep, keep))
	if err == nil && f.Truncate(0) == nil {
		_, _ = f.Write(tail[bytes.IndexByte(tail, '\n')+1:])
	}
}

// ProcessGroup 用同一组管理子进程和它的后代。Done 关闭时已经回收直接子进程。
type ProcessGroup struct {
	cmd   *exec.Cmd
	group processGroup
	done  chan struct{}
	err   error
}

func StartGroup(cmd *exec.Cmd) (*ProcessGroup, error) {
	detach(cmd)
	if err := cmd.Start(); err != nil {
		return nil, SystemError(err)
	}
	p := &ProcessGroup{cmd: cmd, group: groupFor(cmd.Process), done: make(chan struct{})}
	go func() {
		err := cmd.Wait()
		if _, exited := errors.AsType[*exec.ExitError](err); !exited {
			p.err = err
		}
		close(p.done)
	}()
	return p, nil
}

func (p *ProcessGroup) PID() int              { return p.cmd.Process.Pid }
func (p *ProcessGroup) Done() <-chan struct{} { return p.done }
func (p *ProcessGroup) Wait() (*os.ProcessState, error) {
	<-p.done
	return p.cmd.ProcessState, p.err
}

// Close 释放 Windows 作业句柄。调用者负责先等到完成或调用 Finish。
func (p *ProcessGroup) Close() { p.group.close() }
func (p *ProcessGroup) Finish(grace time.Duration) error {
	if err := p.group.finish(grace); err != nil {
		return err
	}
	_, err := p.Wait()
	return err
}

// LaunchCommand 是调用 StartOwned 的程序要接住的内部子命令，收到就交给 LaunchOwned。
const LaunchCommand = "_launch"

// LaunchOwned 是 StartOwned 在 Windows 上先起的那一步：收到放行的一个字节才启动真正的命令，
// 这时自己已经在作业里，命令再起什么都跑不出去。
func LaunchOwned(argv []string) (int, error) {
	gate := []byte{0}
	if _, err := io.ReadFull(os.Stdin, gate); err != nil || gate[0] != 1 || len(argv) == 0 {
		return 0, Errorf("exec", "进程尚未加入作业")
	}
	cmd := exec.Command(argv[0], argv[1:]...)
	cmd.Stdout, cmd.Stderr = os.Stdout, os.Stderr
	if err := cmd.Run(); cmd.ProcessState == nil {
		return 0, Errorf("exec", "无法启动命令：%v", SystemError(err))
	}
	return ExitCode(cmd.ProcessState), nil
}

// ExitCode 照 shell 的写法，被信号结束的是 128 加信号。
func ExitCode(state *os.ProcessState) int {
	if code := state.ExitCode(); code >= 0 {
		return code
	}
	return 128 + endSignal(state)
}

// IsolateEnv 让命令从自己所在的目录认仓库，不带上叫它的会话、hook 和临时的 git 配置。
// 清单和 Rust 的 isolate_test_env 一样。
func IsolateEnv(cmd *exec.Cmd) {
	RemoveEnv(cmd, slices.Concat(locationVars, hookVars, callerVars)...)
	cmd.Env = slices.DeleteFunc(cmd.Env, func(pair string) bool {
		return strings.HasPrefix(pair, "GIT_CONFIG_KEY_") || strings.HasPrefix(pair, "GIT_CONFIG_VALUE_")
	})
	// `aigit setup` 会装后台服务，不能碰到这台机器正在用的那个。
	cmd.Env = append(cmd.Env, "AIGIT_NO_SERVICE=1")
}

var callerVars = []string{
	"AIGIT_EXE", "AIGIT_AGENT", "AIGIT_CARD_ID", "AIGIT_CARD_EXECUTION", "CODEX_THREAD_ID", "CLAUDE_CODE_SESSION_ID",
	"ANTIGRAVITY_ROOT_CONVERSATION_ID", "ANTIGRAVITY_CONVERSATION_ID", "DSH_SESSION_ID",
	"AIGIT_AGENT_LOG", "AIGIT_AGENT_REPLY", "CLAUDE_CODE_MESSAGING_SOCKET",
	"CLAUDE_CODE_MESSAGING_TOKEN", "ANTIGRAVITY_SERVER_CSRF_TOKEN", "AIGIT_AGY_WAKE",
	"GIT_NAMESPACE", "GIT_SHALLOW_FILE", "GIT_GRAFT_FILE", "GIT_QUARANTINE_PATH",
	"GIT_REPLACE_REF_BASE", "GIT_SUPER_PREFIX", "GIT_CONFIG", "GIT_CONFIG_PARAMETERS",
	"GIT_CONFIG_SYSTEM", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_LOCAL", "GIT_CONFIG_COUNT",
}

// ExitStatus 沿用 Rust 插件写入日志和卡片的退出状态格式。
func ExitStatus(state *os.ProcessState) string {
	if code := state.ExitCode(); code >= 0 {
		return fmt.Sprintf("exit status: %d", code)
	}
	return signalStatus(state)
}

// RunWithTimeout 同时等程序退出和输出管道关闭。超时后杀掉整组，
// 即使另起一组的后代仍拿着管道，也只再等原来的 200 毫秒。
func RunWithTimeout(cmd *exec.Cmd, limit time.Duration) (*os.ProcessState, []byte, bool, error) {
	var stderr bytes.Buffer
	cmd.Stderr, cmd.Stdout = &stderr, io.Discard
	p, err := StartGroup(cmd)
	if err != nil {
		return nil, nil, false, err
	}
	defer p.Close()
	select {
	case <-p.Done():
		state, err := p.Wait()
		return state, stderr.Bytes(), false, err
	case <-time.After(limit):
		p.group.kill()
		_ = cmd.Process.Kill()
		select {
		case <-p.Done():
		case <-time.After(200 * time.Millisecond):
		}
		return nil, nil, true, nil
	}
}
