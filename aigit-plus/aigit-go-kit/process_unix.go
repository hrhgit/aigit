//go:build unix

package kit

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"syscall"
	"time"

	"golang.org/x/sys/unix"
)

const probeMode = os.O_RDONLY

// 让子进程也持有同一把锁。父进程被杀时，锁随最后一个句柄关闭才释放。
func (l *FileLock) Inherit(cmd *exec.Cmd) { cmd.Stdin = l.file }

func detach(cmd *exec.Cmd) { cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true} }
func replace(path string) error {
	return syscall.Exec(path, append([]string{path}, os.Args[1:]...), os.Environ())
}

type processGroup int

func groupFor(process *os.Process) processGroup { return processGroup(process.Pid) }
func (g processGroup) close()                   {}
func (g processGroup) kill() {
	if g > 1 {
		_ = syscall.Kill(-int(g), syscall.SIGKILL)
	}
}

// FinishOrphanGroup 接管记录中的旧进程组。Linux 上重启前的组号已经失效。
func FinishOrphanGroup(pid int, started int64, grace time.Duration) error {
	if pid < 2 || pid > 1<<31-1 {
		return nil
	}
	if started > 0 {
		data, _ := os.ReadFile("/proc/stat")
		for line := range strings.Lines(string(data)) {
			if text, ok := strings.CutPrefix(line, "btime "); ok {
				if boot, err := strconv.ParseInt(strings.TrimSpace(text), 10, 64); err == nil && started < boot {
					return nil
				}
				break
			}
		}
	}
	return processGroup(pid).finish(grace)
}

func (g processGroup) finish(grace time.Duration) error {
	if g <= 1 || int(g) == syscall.Getpgrp() {
		return fmt.Errorf("无效的子进程组")
	}
	until := time.Now().Add(grace)
	sig := syscall.SIGTERM
	for {
		err := syscall.Kill(-int(g), sig)
		if errors.Is(err, syscall.ESRCH) || errors.Is(err, syscall.EPERM) && groupFinished(int(g)) {
			return nil
		}
		if err != nil || sig == syscall.SIGKILL {
			return err
		}
		if sig == 0 {
			time.Sleep(20 * time.Millisecond)
		}
		sig = 0
		if !time.Now().Before(until) {
			sig = syscall.SIGKILL
		}
	}
}

func signalStatus(state *os.ProcessState) string {
	status := state.Sys().(syscall.WaitStatus)
	sig := status.Signal()
	message := fmt.Sprintf("signal: %d", sig)
	if name := unix.SignalName(sig); name != "" {
		message += " (" + name + ")"
	}
	if status.CoreDump() {
		message += " (core dumped)"
	}
	return message
}
