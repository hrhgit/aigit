package main

import (
	"crypto/sha256"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type slot struct {
	dir     string
	syncDir bool
	lock    *kit.FileLock
}

func (d *dispatch) slotRoot() (string, error) {
	root, err := d.git.Config("aigit-dispatch.root")
	if err != nil {
		return "", err
	}
	if root != nil {
		return *root, nil
	}
	home := kit.HomeDir()
	if home == "" {
		return "", kit.Errorf("no_home", "找不到用户目录")
	}
	common := d.git.CommonDir
	name := filepath.Base(filepath.Dir(common))
	hash := sha256.Sum256([]byte(common))
	return filepath.Join(home, "aigit-cards", fmt.Sprintf("%s-%x", name, hash[:3])), nil
}

func (d *dispatch) hold(dir string) (*slot, error) {
	n, err := strconv.ParseUint(filepath.Base(dir), 10, 64)
	info, statErr := os.Stat(dir)
	if err != nil || statErr != nil || !info.IsDir() {
		return nil, kit.Errorf("dir", "回不到原来的工作目录 %s", dir)
	}
	lock, err := kit.TryLock(d.file(fmt.Sprintf("slot-%d", n), "lock"))
	if err != nil {
		return nil, err
	}
	if lock == nil {
		return nil, kit.Errorf("busy", "工作目录 %s 正在使用", dir)
	}
	return &slot{dir: dir, lock: lock}, nil
}

// 新卡只能复用没有别的卡认领、改动也已落地的目录。
func (d *dispatch) take(b *batch, deadline *int64) (*slot, error) {
	root, err := d.slotRoot()
	if err != nil {
		return nil, err
	}
	for n := 1; ; n++ {
		if err := checkDeadline(deadline); err != nil {
			return nil, err
		}
		number := strconv.Itoa(n)
		lock, err := kit.TryLock(d.file("slot-"+number, "lock"))
		if err != nil {
			return nil, err
		}
		if lock == nil {
			continue
		}
		dir := filepath.Join(root, number)
		if b.claimed(dir) {
			lock.Unlock()
			continue
		}
		reuse := exists(dir)
		var reason string
		if reuse {
			reason, err = unlanded(dir, deadline)
		} else {
			err = command(d.cwd, nil, "connect", dir, "--name", "dispatch-"+number)
		}
		if err == nil && reason == "" {
			return &slot{dir, reuse, lock}, nil
		}
		lock.Unlock()
		if err != nil {
			return nil, err
		}
	}
}

type changeStatus struct {
	Queue *struct {
		Ended any `json:"ended" kit:"optional"`
	} `json:"queue"`
	Conflicts []struct {
		With  *string  `json:"with"`
		Paths []string `json:"paths"`
	} `json:"conflicts"`
}

func unlanded(dir string, deadline *int64) (string, error) {
	for {
		if err := checkDeadline(deadline); err != nil {
			return "", err
		}
		var answer struct {
			Status *changeStatus `json:"status" kit:"nullable"`
		}
		if err := command(dir, &answer, "status", "--no-plugins"); err != nil {
			return "", err
		}
		if change := answer.Status; change != nil {
			if change.Queue != nil && change.Queue.Ended == nil {
				time.Sleep(time.Second)
				continue
			}
			var paths []string
			for _, c := range change.Conflicts {
				if c.With == nil {
					paths = append(paths, c.Paths...)
				}
			}
			if len(paths) > 0 {
				return "改动和主干冲突，没有落地：" + strings.Join(paths, "、") + "。运行 `aigit merge`，在文件里解掉冲突标记，再运行 `aigit land`", nil
			}
		}
		out, err := kit.GitAt(dir, "git status", nil, nil, "status", "--porcelain")
		if err != nil {
			return "", err
		}
		if answer.Status != nil || len(out) > 0 {
			return "改动还没有落到主干。用 `aigit status` 看原因，处理好后运行 `aigit land`", nil
		}
		return "", nil
	}
}
