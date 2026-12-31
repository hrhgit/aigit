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
		return errors.New("未能建立独立的 Windows 作业，未启动测试命令")
	}
	return windows.TerminateJobObject(windows.Handle(g), 1)
}

// Windows 的组由作业句柄管理，不能用进程号接管。
func FinishOrphanGroup(int, int64, time.Duration) error { return nil }

func signalStatus(state *os.ProcessState) string { return state.String() }
