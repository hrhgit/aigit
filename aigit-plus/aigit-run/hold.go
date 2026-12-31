package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 命令跑的时候占住它所在的工作目录，主干的新内容先不并进来。被强行杀掉就没人续，到期失效。

const (
	leaseSecs  = 15
	renewAfter = leaseSecs * time.Second / 3
	retryAfter = time.Second
	// aigit hold 按整秒算，占位最多会短一秒。
	protected = (leaseSecs - 1) * time.Second
)

// lease 记着目录最后一次确知占住是什么时候，中间断没断过。
type lease struct {
	heldAt   time.Time
	failedAt time.Time // 零值是没失败
	lapsed   bool
}

func (l *lease) due(now time.Time) bool {
	if !l.failedAt.IsZero() {
		return now.Sub(l.failedAt) >= retryAfter
	}
	return now.Sub(l.heldAt) >= renewAfter
}

// check 在续上或结束时调用，之前断过就一直记着。
func (l *lease) check(now time.Time) { l.lapsed = l.lapsed || now.Sub(l.heldAt) > protected }

// renewed 从发出请求的时刻算起，实际只会占得更久。
func (l *lease) renewed(asked, done time.Time) {
	l.check(done)
	l.heldAt, l.failedAt = asked, time.Time{}
}

// hold 是空的时候没有占位，各方法都不做事。
type hold struct {
	root, key string
	lease     lease
}

// takeHold 占住目录。没接入的目录或找不到 aigit 时不占，命令照样能跑。
func takeHold(p place, scratch string) (*hold, error) {
	if p.git == nil || p.git.WorkTree == "" || !connected(p.git) {
		return nil, nil
	}
	if _, err := exec.LookPath(kit.Command(p.dir, "").Path); err != nil {
		return nil, nil
	}
	h := &hold{root: p.git.WorkTree, key: fmt.Sprintf("aigit-run-%016x", kit.FNV1a64(scratch))}
	h.lease.heldAt = time.Now()
	return h, h.ask(h.key, "--for", strconv.Itoa(leaseSecs))
}

func connected(git *kit.Git) bool {
	// 插件可能在建中心之前就写了自己的数据。
	if info, err := os.Stat(filepath.Join(git.DataDir(), "hooks")); err != nil || !info.IsDir() {
		if main, err := git.ReadRef("refs/aigit/main"); err != nil || main == nil {
			return false
		}
	}
	// 建中心时主目录已经对齐，那时还没有目录号。
	if git.GitDir == git.CommonDir {
		return true
	}
	info, err := os.Stat(filepath.Join(git.GitDir, "aigit-dir-id"))
	return err == nil && info.Mode().IsRegular()
}

func (h *hold) ask(args ...string) error {
	var answer map[string]any
	return kit.Aigit(h.root, &answer, append(append([]string{"hold"}, args...), "--json")...)
}

// renewIfDue 没续上不停命令，这不怪它，占位通常也撑得到重试。
func (h *hold) renewIfDue() {
	asked := time.Now()
	if h == nil || !h.lease.due(asked) {
		return
	}
	err := h.ask(h.key, "--for", strconv.Itoa(leaseSecs))
	if err == nil {
		h.lease.renewed(asked, time.Now())
		return
	}
	first := h.lease.failedAt.IsZero()
	h.lease.failedAt = time.Now()
	if first {
		warn(kit.AsError(err).Code, "目录占位没续上，命令照常跑，会接着重试：%v", err)
	}
}

func (h *hold) release() {
	if h == nil {
		return
	}
	h.lease.check(time.Now())
	if h.lease.lapsed {
		warn("hold_lapsed", "运行期间目录占位断过，主干的新内容可能已并进 %s。结果可疑就重跑一次", h.root)
	}
	if err := h.ask("--release", h.key); err != nil {
		warn(kit.AsError(err).Code, "没能放开目录占位：%v", err)
	}
}
