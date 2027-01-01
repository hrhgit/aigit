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
	queue, err := unix.Kqueue()
	if err != nil {
		return false, err
	}
	defer func() { _ = unix.Close(queue) }()
	events := []unix.Kevent_t{{Ident: uint64(closed.Fd()), Filter: unix.EVFILT_READ, Flags: unix.EV_ADD}}
	for dir := range dirs {
		file, err := os.Open(dir)
		if err != nil {
			return false, err
		}
		defer func() { _ = file.Close() }()
		events = append(events, unix.Kevent_t{Ident: uint64(file.Fd()), Filter: unix.EVFILT_VNODE,
			Flags: unix.EV_ADD, Fflags: unix.NOTE_WRITE | unix.NOTE_DELETE | unix.NOTE_RENAME})
	}
	if _, err := unix.Kevent(queue, events, nil, nil); err != nil {
		return false, err
	}
	if w.Changed() {
		return true, nil
	}
	_, err = unix.Kevent(queue, nil, events[:1], nil)
	return false, err
}
