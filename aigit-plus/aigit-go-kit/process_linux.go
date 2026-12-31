package kit

import "golang.org/x/sys/unix"

func groupFinished(int) bool { return false }

// Nice 是本进程的优先级，0 是平常，19 最低。Linux 的系统调用给的是 20 减去它。
func Nice() int {
	value, err := unix.Getpriority(unix.PRIO_PROCESS, 0)
	if err != nil {
		return 0
	}
	return 20 - value
}
