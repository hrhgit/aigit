package main

import (
	"errors"
	"fmt"
	"os/exec"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const networkBudget = 3 * time.Second

const localRef = "refs/heads/main"
const remoteRef = "refs/remotes/origin/main"

type conflict struct {
	Dir    string `json:"dir"`
	Local  string `json:"local"`
	Remote string `json:"remote"`
}

type state struct {
	conflict
	enabled bool
	ahead   bool
	behind  bool
}

func (s state) diverged() bool { return s.ahead && s.behind }

func conflictMessage(conflicts []conflict) string {
	if len(conflicts) == 0 {
		return ""
	}
	return fmt.Sprintf("\n%d 个留底目录有冲突，双方版本已保留。请用 aigit keep status 查看并选择。", len(conflicts))
}

func (r history) ref(name string) (string, error) {
	return r.run("for-each-ref", "--format=%(objectname)", name)
}

func (r history) state() (state, error) {
	s := state{conflict: conflict{Dir: r.dir}}
	remote, err := r.run("remote")
	if err != nil || remote == "" {
		return s, err
	}
	s.enabled = true
	s.Local, err = r.ref(localRef)
	if err != nil {
		return s, err
	}
	s.Remote, err = r.ref(remoteRef)
	if err != nil || s.Local == s.Remote {
		return s, err
	}
	if s.Local == "" || s.Remote == "" {
		s.ahead, s.behind = s.Local != "", s.Remote != ""
		return s, nil
	}
	count, err := r.run("rev-list", "--left-right", "--count", s.Local+"..."+s.Remote)
	if err != nil {
		return s, err
	}
	left, right, ok := strings.Cut(count, "\t")
	if !ok {
		return s, kit.Errorf("git", "无法核对两边历史")
	}
	s.ahead, s.behind = left != "0", right != "0"
	return s, nil
}

// 一次保存共用一个截止时间，取回和推送都包括连接后的等待。
func (r history) network(deadline time.Time, args ...string) error {
	remaining := time.Until(deadline)
	if remaining > 0 {
		status, _, expired, err := kit.RunWithTimeout(r.command(args...), remaining)
		if err != nil {
			return err
		}
		if !expired {
			if !status.Success() {
				return kit.Errorf("git", "留底库 %s 失败：%s", args[0], kit.ExitStatus(status))
			}
			return nil
		}
	}
	return kit.Errorf("offline", "私有库同步超时，本机版本已保留，下次保存再试")
}

func (r history) fetch(deadline time.Time) (state, error) {
	remote, err := r.run("remote")
	if err != nil || remote == "" {
		return state{}, err
	}
	if err := r.network(deadline, "fetch", "--no-tags", "--no-write-fetch-head", "--prune", "origin"); err != nil {
		return state{}, kit.Errorf("offline", "本机已保存，私有库未能取回，下次保存再试")
	}
	return r.state()
}

func (r history) push(deadline time.Time) error {
	err := r.network(deadline, "push", "origin", localRef+":"+localRef)
	if err != nil && !kit.IsCode(err, "offline") {
		return kit.Errorf("sync", "本机已保存，私有库未接受推送，请重新保存核对")
	}
	return err
}

func (r history) sync(deadline time.Time) (*conflict, error) {
	s, err := r.fetch(deadline)
	if err != nil || !s.enabled {
		return nil, err
	}
	if s.diverged() {
		tree, err := r.mergeTree(s)
		if err != nil {
			return nil, err
		}
		if tree == "" {
			return &s.conflict, nil
		}
		if err := r.apply(tree); err != nil {
			return nil, err
		}
		if err := r.commit(tree, s.Local, s.Remote); err != nil {
			return nil, err
		}
	} else if s.behind {
		if err := r.apply(s.Remote); err != nil {
			return nil, err
		}
		_, err := r.run("update-ref", localRef, s.Remote, s.Local)
		return nil, err
	}
	if s.ahead {
		return nil, r.push(deadline)
	}
	return nil, nil
}

// 两方都动了同一路径时，即使 Git 能自动合并文本也交给人选。
// 无共同版本时，双方各自的全部文件都算新增。
func (r history) mergeTree(s state) (string, error) {
	base, err := r.tryGit("merge-base", s.Local, s.Remote)
	if err != nil {
		return "", err
	}
	changed := func(id string) (string, error) {
		if base == "" {
			return r.run("ls-tree", "--name-only", "-r", "-z", id)
		}
		return r.run("diff", "--no-renames", "--name-only", "-z", base, id)
	}
	left, err := changed(s.Local)
	if err != nil {
		return "", err
	}
	right, err := changed(s.Remote)
	if err != nil {
		return "", err
	}
	paths := map[string]bool{}
	for path := range strings.SplitSeq(left, "\x00") {
		paths[path] = true
	}
	for path := range strings.SplitSeq(right, "\x00") {
		if path != "" && paths[path] {
			return "", nil
		}
	}
	return r.tryGit("merge-tree", "--write-tree", "--no-messages", "--allow-unrelated-histories", s.Local, s.Remote)
}

// merge-base 的 1 表示没有共同版本，merge-tree 的 1 表示冲突。
func (r history) tryGit(args ...string) (string, error) {
	out, err := r.command(args...).Output()
	var exit *exec.ExitError
	if errors.As(err, &exit) && exit.ExitCode() == 1 {
		return "", nil
	}
	if err != nil {
		return "", kit.Errorf("git", "留底库 %s 失败：%v", args[0], err)
	}
	return strings.TrimSpace(string(out)), nil
}

func (r history) resolve(expected string) error {
	if _, err := r.save(); err != nil {
		return err
	}
	deadline := time.Now().Add(networkBudget)
	s, err := r.fetch(deadline)
	if err != nil {
		return err
	}
	if !s.diverged() || expected != s.Remote {
		return kit.Errorf("conflict", "对方版本有变化或没有冲突，请重新核对")
	}
	tree, err := r.run("write-tree")
	if err != nil {
		return err
	}
	if err := r.commit(tree, s.Local, s.Remote); err != nil {
		return err
	}
	return r.push(deadline)
}
