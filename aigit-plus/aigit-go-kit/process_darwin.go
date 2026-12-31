package kit

import "golang.org/x/sys/unix"

// macOS 对只剩退出中或已退出进程的组也可能返回 EPERM。
func groupFinished(pid int) bool {
	const (
		zombie  = 5      // SZOMB
		exiting = 0x2000 // P_WEXIT，已经进入退出流程，内核不再接收信号
	)
	members, err := unix.SysctlKinfoProcSlice("kern.proc.pgrp", pid)
	if err != nil {
		return false
	}
	for _, p := range members {
		if int(p.Eproc.Pgid) != pid {
			continue
		}
		if p.Proc.P_stat != zombie && p.Proc.P_flag&exiting == 0 {
			return false
		}
	}
	return true
}

// Nice 是本进程的优先级，0 是平常，19 最低。
func Nice() int {
	value, err := unix.Getpriority(unix.PRIO_PROCESS, 0)
	if err != nil {
		return 0
	}
	return value
}
