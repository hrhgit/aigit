package multi

import (
	"os"

	"golang.org/x/sys/unix"
)

func (w *RefWatch) sleep(closed *os.File) (bool, error) {
	dirs, err := w.directories()
	if err != nil {
		return false, err
	}
	queue, err := unix.InotifyInit1(unix.IN_CLOEXEC)
	if err != nil {
		return false, err
	}
	defer func() { _ = unix.Close(queue) }()
	const mask = unix.IN_CREATE | unix.IN_DELETE | unix.IN_MOVE | unix.IN_DELETE_SELF | unix.IN_MOVE_SELF | unix.IN_CLOSE_WRITE
	for dir := range dirs {
		if _, err := unix.InotifyAddWatch(queue, dir, mask); err != nil {
			return false, err
		}
	}
	if w.Changed() {
		return true, nil
	}
	fds := []unix.PollFd{{Fd: int32(closed.Fd()), Events: unix.POLLIN}, {Fd: int32(queue), Events: unix.POLLIN}}
	_, err = unix.Poll(fds, -1)
	return false, err
}
