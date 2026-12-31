package kit

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"sync/atomic"
	"time"
)

// FileLock 是持有的排他文件锁，和 Rust 插件用的是同一种，两边互相挡得住。
type FileLock struct{ file *os.File }

// Unlock 放锁。进程退出时系统也会放。
func (l *FileLock) Unlock() {
	_ = unlock(l.file)
	_ = l.file.Close()
}

// TryLock 只试一次。别人已持有锁时返回 nil, nil。
func TryLock(path string) (*FileLock, error) { return tryLock(path, 0) }

// LockBusy 只探测已有锁，查状态不留下新文件。
func LockBusy(path string) (bool, error) {
	info, err := os.Lstat(path)
	if os.IsNotExist(err) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	if info.Mode()&fs.ModeSymlink != 0 {
		return false, fmt.Errorf("锁路径不能是符号链接：%s", path)
	}
	f, err := os.OpenFile(path, probeMode, 0)
	if os.IsNotExist(err) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	defer func() { _ = f.Close() }()
	held, err := lock(f, false)
	return !held && err == nil, err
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
	return writeAtomic(path, data, 0o666, false)
}

// WritePrivateAtomic 供仅当前用户可读写的派工记录使用。
func WritePrivateAtomic(path string, data []byte) error {
	parent := filepath.Dir(path)
	if err := os.MkdirAll(parent, 0o777); err != nil {
		return err
	}
	if err := writeAtomic(path, data, 0o600, false); err != nil {
		return err
	}
	syncParent(parent)
	return nil
}

func syncParent(parent string) {
	if dir, err := os.Open(parent); err == nil {
		_ = dir.Sync()
		_ = dir.Close()
	}
}

// WriteFileAtomic 和 Rust 的 fsutil::write_atomic 共用写入顺序。
// 交接等需要持久化的写入先同步文件，替换成功后再尽力同步父目录。
func WriteFileAtomic(path string, data []byte, durable bool) error {
	parent := filepath.Dir(path)
	if err := os.MkdirAll(parent, 0777); err != nil {
		return err
	}
	if err := writeAtomic(path, data, 0666, durable); err != nil {
		return err
	}
	if durable {
		syncParent(parent)
	}
	return nil
}

// WriteCacheAtomic 用于能重算的私有记录。
func WriteCacheAtomic(path string, data []byte) error {
	if err := os.MkdirAll(filepath.Dir(path), 0777); err != nil {
		return err
	}
	return writeAtomic(path, data, 0600, false)
}

var tempSequence atomic.Uint64

func writeAtomic(path string, data []byte, mode fs.FileMode, durable bool) error {
	temp := fmt.Sprintf("%s.%d.%d.tmp", path, os.Getpid(), tempSequence.Add(1)-1)
	file, err := os.OpenFile(temp, os.O_WRONLY|os.O_CREATE|os.O_EXCL, mode)
	if err != nil {
		return err
	}
	_, err = file.Write(data)
	if err == nil && durable {
		err = file.Sync()
	}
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
