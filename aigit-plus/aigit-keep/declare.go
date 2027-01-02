package main

import (
	"errors"
	"os"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func declare(g *kit.Git, dirs []string, dir, remote string) error {
	if g.WorkTree == "" {
		return kit.Errorf("not_a_worktree", "请在工作目录声明留底")
	}
	for _, old := range dirs {
		if old != dir && (strings.HasPrefix(old, dir) || strings.HasPrefix(dir, old)) {
			return kit.Errorf("overlap", "留底目录不能互相包含")
		}
	}
	if remote != "" {
		if err := checkRemote(g, remote); err != nil {
			return err
		}
	}
	// 与清理和快照共用现有锁。先检查各树，再安装忽略，最后公布配置。
	disk, err := kit.Lock(filepath.Join(g.DataDir(), "disk", "lock"))
	if err != nil {
		return err
	}
	defer disk.Unlock()
	list, err := g.Run(nil, "worktree", "list", "--porcelain", "-z")
	if err != nil {
		return err
	}
	var trees []*kit.Git
	for field := range strings.SplitSeq(string(list), "\x00") {
		root, ok := strings.CutPrefix(field, "worktree ")
		if !ok {
			continue
		}
		tree, err := kit.DiscoverWorktree(root)
		if err != nil {
			return err
		}
		lock, err := kit.TryLock(filepath.Join(tree.GitDir, "aigit-work.lock"))
		if err != nil {
			return err
		}
		if lock == nil {
			return kit.Errorf("busy", "工作目录正在记版本，请在停止写入后重试")
		}
		defer lock.Unlock()
		trees = append(trees, tree)
		tracked, _, err := kit.GitOutput(tree.WorkTree, "检查跟踪文件", nil, "--literal-pathspecs", "ls-files", "-z", "--cached", "--", relative(dir))
		if err != nil {
			return err
		}
		if len(tracked) != 0 {
			return kit.Errorf("tracked", "已有跟踪或暂存的文件，请另选目录")
		}
	}
	if len(trees) == 0 {
		return kit.Errorf("repo", "无法核对工作目录")
	}
	if err := checkHistory(g, []string{dir}, "--all", "--reflog"); err != nil {
		return err
	}
	if err := ignore(g, dir); err != nil {
		return err
	}
	for _, tree := range trees {
		if err := checkIgnored(tree.WorkTree, dir); err != nil {
			return err
		}
	}
	if err := installHook(g); err != nil {
		return err
	}
	if err := g.SetConfig(turnKey, turnListener); err != nil {
		return err
	}
	for _, old := range dirs {
		if old == dir {
			if remote == "" {
				return nil
			}
			repo, err := openHistory(g, dir)
			if err != nil {
				return err
			}
			return repo.configureRemote(remote)
		}
	}
	if err := initHistory(g, dir); err != nil {
		return err
	}
	if remote != "" {
		repo, err := openHistory(g, dir)
		if err != nil {
			return err
		}
		if err := repo.configureRemote(remote); err != nil {
			return err
		}
	}
	_, err = g.Run(nil, "config", "--local", "--add", kit.KeepKey, dir)
	return err
}

func relative(dir string) string { return strings.Trim(dir, "/") }

func checkHistory(g *kit.Git, dirs []string, revisions ...string) error {
	args := []string{"--literal-pathspecs", "rev-list", "--full-history", "--max-count=1"}
	args = append(args, revisions...)
	args = append(args, "--")
	for _, dir := range dirs {
		args = append(args, relative(dir))
	}
	out, err := g.Run(nil, args...)
	if err != nil {
		return err
	}
	if len(out) > 0 {
		return kit.Errorf("history", "留底路径曾出现在提交 %s，拒绝声明或推送", strings.TrimSpace(string(out)))
	}
	return nil
}

func ignore(g *kit.Git, dir string) error {
	path := filepath.Join(g.CommonDir, "info", "exclude")
	data, err := os.ReadFile(path)
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	for line := range strings.SplitSeq(string(data), "\n") {
		if line == dir {
			return nil
		}
	}
	if len(data) > 0 && data[len(data)-1] != '\n' {
		data = append(data, '\n')
	}
	return kit.WriteAtomic(path, append(data, dir+"\n"...))
}

func checkIgnored(root, dir string) error {
	_, _, err := kit.GitOutput(root, "检查忽略", nil, "check-ignore", "-q", "--", relative(dir)+"/.aigit-keep-check")
	if err != nil {
		return kit.Errorf("unprotected", "Git 忽略规则未生效，请检查 .gitignore 中的反选")
	}
	return nil
}
