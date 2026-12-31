package kit

import (
	"os"
	"path/filepath"
	"strings"
)

// DiscoverLocal 供每次工具调用都会经过的命令使用。按 Rust 的 discover_dirs
// 直接识别普通仓库和链接工作目录。遇到自定义工作目录等布局再交给 git 解析。
func DiscoverLocal(start string) (*Git, error) {
	return discoverLocal(start, true)
}

func discoverLocal(start string, allowFile bool) (*Git, error) {
	path, err := filepath.Abs(start)
	if err == nil {
		path, err = filepath.EvalSymlinks(path)
	}
	if err == nil && start != "" && os.Getenv("GIT_CEILING_DIRECTORIES") == "" {
		if info, e := os.Stat(path); e == nil && info.Mode().IsRegular() {
			if !allowFile {
				return discover(start, false)
			}
			path = filepath.Dir(path)
		}
		for dir := path; ; dir = filepath.Dir(dir) {
			dot := filepath.Join(dir, ".git")
			info, err := os.Lstat(dot)
			if err == nil {
				if info.Mode().IsRegular() {
					data, e := os.ReadFile(dot)
					raw, ok := strings.CutPrefix(string(data), "gitdir: ")
					if e != nil || !ok {
						break
					}
					dot = joinGitPath(dir, raw)
				} else if !info.IsDir() {
					break
				}
				if g := localGit(dir, dot); g != nil {
					return g, nil
				}
				break
			}
			if !os.IsNotExist(err) {
				break
			}
			if regular(filepath.Join(dir, "HEAD")) &&
				(isDir(filepath.Join(dir, "objects")) &&
					regular(filepath.Join(dir, "config")) || regular(filepath.Join(dir, "commondir"))) {
				if g := localGit("", dir); g != nil {
					return g, nil
				}
				break
			}
			if filepath.Dir(dir) == dir {
				break
			}
		}
	}
	return discover(start, allowFile)
}

func regular(path string) bool {
	info, err := os.Stat(path)
	return err == nil && info.Mode().IsRegular()
}

func localGit(work, dot string) *Git {
	if !regular(filepath.Join(dot, "HEAD")) {
		return nil
	}
	gitDir, err := filepath.EvalSymlinks(dot)
	if err != nil {
		return nil
	}
	common := gitDir
	data, err := os.ReadFile(filepath.Join(gitDir, "commondir"))
	if err == nil {
		common, err = filepath.EvalSymlinks(joinGitPath(gitDir, string(data)))
		if err != nil {
			return nil
		}
	} else if !os.IsNotExist(err) {
		return nil
	}
	if !isDir(filepath.Join(common, "objects")) || !isDir(filepath.Join(common, "refs")) {
		return nil
	}
	if work != "" && (mentionsWorktree(filepath.Join(common, "config")) || mentionsWorktree(filepath.Join(gitDir, "config.worktree"))) {
		return nil
	}
	return &Git{CommonDir: common, GitDir: gitDir, WorkTree: work}
}

func mentionsWorktree(path string) bool {
	data, err := os.ReadFile(path)
	if err != nil {
		return !os.IsNotExist(err)
	}
	for line := range strings.Lines(string(data)) {
		key, _, _ := strings.Cut(line, "=")
		if strings.EqualFold(strings.TrimSpace(key), "worktree") {
			return true
		}
	}
	return false
}
