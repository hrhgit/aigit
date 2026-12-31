//go:build unix

package kit

import (
	"os"
	"syscall"
)

func Stamp(path string) (FileStamp, error) {
	info, err := os.Stat(path)
	if err != nil {
		return FileStamp{}, err
	}
	stat := info.Sys().(*syscall.Stat_t)
	return FileStamp{FileIdentity{uint64(stat.Dev), uint64(stat.Ino)}, uint64(info.Size()), uint64(max(0, info.ModTime().UnixNano()))}, nil
}
