package multi

import (
	"os"
	"path/filepath"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 版本引用只有 <change>/<commit> 两级。根目录变化才重新枚举，空目录也要登记。
func (w *RefWatch) draftDirs(scanned *kit.FileStamp) error {
	root := filepath.Join(w.dir, VersionPrefix)
	if *scanned == w.files[root] {
		return nil
	}
	*scanned = w.files[root]
	for path := range w.files {
		if filepath.Dir(path) == root {
			delete(w.files, path)
		}
	}
	entries, err := os.ReadDir(root)
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		return err
	}
	for _, entry := range entries {
		if entry.IsDir() {
			path := filepath.Join(root, entry.Name())
			w.files[path] = stat(path)
		}
	}
	return nil
}

// packed-refs 和 tables.list 由 Git 整份换名。目录未创建时观察最近的父目录。
func (w *RefWatch) directories() (map[string]bool, error) {
	dirs := map[string]bool{}
	for path := range w.files {
		for !dirs[path] {
			info, err := os.Stat(path)
			if err == nil && info.IsDir() {
				dirs[path] = true
				break
			}
			if err != nil && !os.IsNotExist(err) {
				return nil, err
			}
			if path == filepath.Dir(path) {
				return nil, os.ErrNotExist
			}
			path = filepath.Dir(path)
		}
	}
	return dirs, nil
}

// 先查回执期间已有的变化。只有空闲才登记系统通知，登记后再查一次。
func (w *RefWatch) wait(closed *os.File, received <-chan struct{}) bool {
	for !w.Changed() {
		select {
		case _, ok := <-received:
			if !ok {
				return false
			}
		default:
		}
		dirty, err := w.sleep(closed)
		if dirty {
			return true
		}
		if err != nil {
			// 系统不支持或监听资源不足时沿用原来的间隔。
			select {
			case _, ok := <-received:
				if !ok {
					return false
				}
			case <-time.After(250 * time.Millisecond):
			}
		}
	}
	return true
}
