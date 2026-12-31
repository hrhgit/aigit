package kit

import (
	"errors"
	"os"
	"os/exec"
	"syscall"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

const probeMode = os.O_RDWR

// Windows 的文件锁不随句柄继承，改由作业在父进程退出时收回子进程。
func (l *FileLock) Inherit(cmd *exec.Cmd) { cmd.Stdin = nil }
func (l *FileLock) Share(*exec.Cmd)       {}

// StartOwned 启动命令并管住它的全部后代，命令读不到标准输入。进程要先启动才能放进作业，
// 所以先起本程序自己的 LaunchCommand 等着，确认进了作业再放行，不给命令抢先起子进程的空当。
func StartOwned(cmd *exec.Cmd) (*ProcessGroup, error) {
	if cmd.Err != nil {
		return nil, cmd.Err
	}
	self, err := os.Executable()
	if err != nil {
		return nil, err
	}
	cmd.Args = append([]string{self, LaunchCommand, "--", cmd.Path}, cmd.Args[1:]...)
	cmd.Path, cmd.Stdin = self, nil
	gate, err := cmd.StdinPipe()
	if err != nil {
		return nil, err
	}
	p, err := StartGroup(cmd)
	if err != nil {
		return nil, err
	}
	if p.group == 0 {
		err = errNoJob
	} else {
		_, err = gate.Write([]byte{1})
	}
	// 命令可能已经跑完，管道也跟着关了，再关一次出错不要紧。
	_ = gate.Close()
	if err != nil {
		p.group.kill()
		_ = cmd.Process.Kill()
		_, _ = p.Wait()
		p.Close()
		return nil, err
	}
	return p, nil
}

// Windows 上不调优先级，和 Rust 插件一样。
func Nice() int                { return 0 }
func LowerGroup(int, int) bool { return false }

func endSignal(*os.ProcessState) int { return 1 }

var errNoJob = errors.New("未能建立独立的 Windows 作业，未启动命令")

func detach(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{CreationFlags: windows.CREATE_NO_WINDOW | windows.CREATE_NEW_PROCESS_GROUP}
}

func replace(path string) error {
	cmd := exec.Command(path, os.Args[1:]...)
	detach(cmd)
	if err := cmd.Start(); err != nil {
		return err
	}
	return cmd.Process.Release()
}

type processGroup windows.Handle

func groupFor(p *os.Process) processGroup {
	job, err := windows.CreateJobObject(nil, nil)
	if err != nil {
		return 0
	}
	var limits windows.JOBOBJECT_EXTENDED_LIMIT_INFORMATION
	limits.BasicLimitInformation.LimitFlags = windows.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
	_, err = windows.SetInformationJobObject(job, windows.JobObjectExtendedLimitInformation, uintptr(unsafe.Pointer(&limits)), uint32(unsafe.Sizeof(limits)))
	if err == nil {
		var process windows.Handle
		process, err = windows.OpenProcess(windows.PROCESS_SET_QUOTA|windows.PROCESS_TERMINATE, false, uint32(p.Pid))
		if err == nil {
			err = windows.AssignProcessToJobObject(job, process)
			_ = windows.CloseHandle(process)
		}
	}
	if err != nil {
		_ = windows.CloseHandle(job)
		return 0
	}
	return processGroup(job)
}

func (g processGroup) close() {
	if g != 0 {
		_ = windows.CloseHandle(windows.Handle(g))
	}
}

func (g processGroup) kill() { _ = g.finish(0) }
func (g processGroup) finish(time.Duration) error {
	if g == 0 {
		return errNoJob
	}
	return windows.TerminateJobObject(windows.Handle(g), 1)
}

// Windows 的组由作业句柄管理，不能用进程号接管。
func FinishOrphanGroup(int, int64, time.Duration) error { return nil }

func signalStatus(state *os.ProcessState) string { return state.String() }
