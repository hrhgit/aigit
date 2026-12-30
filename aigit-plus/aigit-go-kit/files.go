package kit

import (
	"errors"
	"fmt"
	"io/fs"
	"math/rand/v2"
	"os"
	"path/filepath"
	"time"
)

// FileLock 是持有的排他文件锁，和 Rust 插件用的是同一种，两边互相挡得住。
type FileLock struct{ file *os.File }

// Unlock 放锁。进程退出时系统也会放。
func (l *FileLock) Unlock() {
	_ = unlock(l.file)
	_ = l.file.Close()
}

// Lock 等到拿住这个文件的排他锁。
func Lock(path string) (*FileLock, error) {
	file, err := openLock(path)
	if err != nil {
		return nil, err
	}
	if _, err := lock(file, true); err != nil {
		_ = file.Close()
		return nil, err
	}
	return &FileLock{file}, nil
}

// tryLock 最多等 wait 这么久，还被占着就是 nil。
func tryLock(path string, wait time.Duration) (*FileLock, error) {
	file, err := openLock(path)
	if err != nil {
		return nil, err
	}
	for until := time.Now().Add(wait); ; time.Sleep(10 * time.Millisecond) {
		held, err := lock(file, false)
		if held {
			return &FileLock{file}, nil
		}
		if err != nil || time.Now().After(until) {
			_ = file.Close()
			return nil, err
		}
	}
}

func openLock(path string) (*os.File, error) {
	if err := os.MkdirAll(filepath.Dir(path), 0o777); err != nil {
		return nil, err
	}
	if info, err := os.Lstat(path); err == nil && info.Mode()&fs.ModeSymlink != 0 {
		return nil, fmt.Errorf("锁路径不能是符号链接：%s", path)
	}
	return os.OpenFile(path, os.O_RDWR|os.O_CREATE, 0o666)
}

// WriteAtomic 先写旁边的临时文件再换上去，别人读不到写了一半的内容。不等落盘。
func WriteAtomic(path string, data []byte) error {
	temp := fmt.Sprintf("%s.%d.%x.tmp", path, os.Getpid(), rand.Uint64())
	file, err := os.OpenFile(temp, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o666)
	if err != nil {
		return err
	}
	_, err = file.Write(data)
	if err = errors.Join(err, file.Close()); err == nil {
		err = rename(temp, path)
	}
	if err != nil {
		_ = os.Remove(temp)
	}
	return err
}

// rename 在 Windows 上会因为别人正开着文件而失败，稍等再试。
func rename(from, to string) error {
	err := os.Rename(from, to)
	for wait := time.Millisecond; err != nil && busy(err) && wait < 200*time.Millisecond; wait *= 2 {
		time.Sleep(wait)
		err = os.Rename(from, to)
	}
	return err
}
