package main

import (
	"crypto/sha256"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type history struct {
	root  string
	dir   string
	store string
}

func storePath(g *kit.Git, dir string) string {
	return filepath.Join(g.DataDir(), "keep", fmt.Sprintf("%x", sha256.Sum256([]byte(dir))))
}

func initHistory(g *kit.Git, dir string) error {
	repo := history{root: g.WorkTree, dir: dir, store: storePath(g, dir)}
	if err := os.MkdirAll(repo.work(), 0700); err != nil {
		return err
	}
	if err := repo.checkFiles(); err != nil {
		return err
	}
	if err := os.MkdirAll(repo.store, 0700); err != nil {
		return err
	}
	if _, err := repo.run("init", "--bare", "--quiet", "--template=", "--initial-branch=main"); err != nil {
		return err
	}
	_, err := repo.run("config", "--local", "keep.root", g.WorkTree)
	return err
}

func openHistory(g *kit.Git, dir string) (history, error) {
	repo := history{dir: dir, store: storePath(g, dir)}
	root, err := repo.run("config", "--local", "--get", "keep.root")
	if err != nil {
		return repo, err
	}
	repo.root = root
	return repo, nil
}

func (r history) work() string {
	return filepath.Join(r.root, relative(r.dir))
}

// 只用独立库的对象和索引，宿主的 Git 环境不能改变保存位置。
func (r history) command(args ...string) *exec.Cmd {
	cmd := kit.Command(r.store, "git", args...)
	kit.IsolateEnv(cmd)
	cmd.Env = append(cmd.Env, "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL="+os.DevNull,
		"GIT_AUTHOR_NAME=aigit-keep", "GIT_AUTHOR_EMAIL=keep@localhost",
		"GIT_COMMITTER_NAME=aigit-keep", "GIT_COMMITTER_EMAIL=keep@localhost",
		"GIT_TERMINAL_PROMPT=0")
	if r.root != "" && args[0] != "init" {
		cmd.Dir = r.work()
		cmd.Args = append([]string{"git", "--git-dir=" + r.store, "--work-tree=" + r.work()}, args...)
	}
	return cmd
}

func (r history) run(args ...string) (string, error) {
	out, err := r.command(args...).Output()
	if err != nil {
		return "", kit.Errorf("git", "留底库 %s 失败：%v", args[0], err)
	}
	return strings.TrimSuffix(string(out), "\n"), nil
}

func (r history) checkFiles() error {
	private, err := kit.ReadFileRules(r.root, ".aigit/files/private")
	if err != nil {
		return err
	}
	var paths []string
	checkPrivate := !kit.EmptyFileRules(private)
	err = filepath.WalkDir(r.work(), func(path string, entry fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if strings.EqualFold(entry.Name(), ".git") || !entry.IsDir() && !entry.Type().IsRegular() {
			return kit.Errorf("type", "留底目录只支持普通文件和目录")
		}
		if !entry.IsDir() && checkPrivate {
			rel, err := filepath.Rel(r.root, path)
			if err != nil {
				return err
			}
			paths = append(paths, filepath.ToSlash(rel))
		}
		return nil
	})
	if err != nil {
		return err
	}
	return checkPrivatePaths(private, paths)
}

func checkPrivatePaths(private string, paths []string) error {
	var matcher kit.FileMatcher
	defer matcher.Close()
	hits, err := matcher.Matches(private, paths)
	if err != nil {
		return err
	}
	for _, hit := range hits {
		if hit {
			return kit.Errorf("private", "留底目录含私密文件，已停止保存")
		}
	}
	return nil
}

func (r history) versions() ([]string, error) {
	head, err := r.ref("refs/heads/main")
	if err != nil || head == "" {
		return []string{}, err
	}
	out, err := r.run("rev-list", head)
	if err != nil || out == "" {
		return []string{}, err
	}
	return strings.Split(out, "\n"), nil
}

func (r history) save() (bool, error) {
	if err := checkIgnored(r.root, r.dir); err != nil {
		return false, err
	}
	if err := r.checkFiles(); err != nil {
		return false, err
	}
	if _, err := r.run("add", "-f", "-A", "--", "."); err != nil {
		return false, err
	}
	tree, err := r.run("write-tree")
	if err != nil {
		return false, err
	}
	head, err := r.run("for-each-ref", "--format=%(objectname) %(tree)", "refs/heads/main")
	if err != nil {
		return false, err
	}
	parent, old, _ := strings.Cut(head, " ")
	if tree == old {
		return false, nil
	}
	if parent == "" {
		files, err := r.run("ls-files", "-z")
		if err != nil || files == "" {
			return false, err
		}
	}
	return true, r.commit(tree, parent, "")
}

func (r history) commit(tree, parent, other string) error {
	args := []string{"commit-tree", tree, "-m", "保存留底"}
	if parent != "" {
		args = append(args, "-p", parent)
	}
	if other != "" {
		args = append(args, "-p", other)
	}
	commit, err := r.run(args...)
	if err != nil {
		return err
	}
	_, err = r.run("update-ref", "refs/heads/main", commit, parent)
	return err
}

func (r history) apply(id string) error {
	files, err := r.run("ls-tree", "-r", "--name-only", "-z", id)
	if err != nil {
		return err
	}
	rules, err := kit.ReadFileRules(r.root, ".aigit/files/private")
	if err != nil {
		return err
	}
	var paths []string
	for name := range strings.SplitSeq(files, "\x00") {
		if name != "" {
			paths = append(paths, relative(r.dir)+"/"+name)
		}
	}
	if err := checkPrivatePaths(rules, paths); err != nil {
		return err
	}
	_, err = r.run("read-tree", "-m", "-u", id)
	return err
}

func (r history) restore(version string) error {
	if _, err := r.save(); err != nil {
		return err
	}
	versions, err := r.versions()
	if err != nil {
		return err
	}
	for _, id := range versions {
		if version == id {
			if err := r.apply(id); err != nil {
				return err
			}
			_, err = r.save()
			return err
		}
	}
	return kit.Errorf("version", "请从 keep log 选择完整版本号")
}
