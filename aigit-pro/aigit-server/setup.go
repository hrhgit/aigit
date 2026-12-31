package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

const digestKey = "aigit-server.preReceive"

type policy struct {
	Protocol uint32   `json:"protocol"`
	Branch   string   `json:"branch"`
	Identity bool     `json:"identity"`
	Checks   []string `json:"checks"`
}

func quote(text string) string { return "'" + strings.ReplaceAll(text, "'", "'\\''") + "'" }
func hook(p policy) ([]byte, error) {
	program, err := kit.InvokedExe()
	if err != nil {
		return nil, err
	}
	args, err := json.Marshal(p)
	if err != nil {
		return nil, err
	}
	return []byte("#!/bin/sh\n# aigit-server\nexec " + quote(program) + " pre-receive " + quote(string(args)) + "\n"), nil
}

func repository(path string) (*kit.Git, error) {
	info, err := os.Stat(path)
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, kit.SystemError(err)
	}
	if info.IsDir() {
		f, err := os.Open(path)
		if err != nil {
			return nil, kit.SystemError(err)
		}
		_, err = f.Readdirnames(1)
		_ = f.Close()
		if err == io.EOF {
			return nil, nil
		}
		if err != nil {
			return nil, kit.SystemError(err)
		}
	}
	g, err := kit.DiscoverWorktree(path)
	if err != nil {
		return nil, err
	}
	bare, err := g.ConfigBool("core.bare", false)
	if err != nil {
		return nil, err
	}
	if !bare || kit.DirKey(path) != g.CommonDir {
		return nil, kit.Errorf("not_bare", "%s 需要是裸仓库或空目录", path)
	}
	hooks, err := g.Config("core.hooksPath")
	if err != nil {
		return nil, err
	}
	if hooks != nil {
		return nil, kit.Errorf("hooks_path", "仓库已指定 core.hooksPath，请先核对共用钩子的位置")
	}
	return g, nil
}

func digest(data []byte) string { return fmt.Sprintf("%x", sha256.Sum256(data)) }
func inspectHook(path string, contents []byte, saved string) (bool, bool, error) {
	info, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		return false, false, nil
	}
	if err != nil {
		return false, false, kit.SystemError(err)
	}
	if !info.Mode().IsRegular() {
		return false, false, kit.Errorf("hook_conflict", "原有 pre-receive 不是普通文件，已保留")
	}
	before, err := os.ReadFile(path)
	if err != nil {
		return false, false, kit.SystemError(err)
	}
	match := bytes.Equal(before, contents)
	if !match && saved != digest(before) {
		return false, false, kit.Errorf("hook_conflict", "原有钩子已保留，请核对 %s", path)
	}
	return true, match, nil
}

func configure(path string, p policy, dry, remove bool) (map[string]any, error) {
	g, err := repository(path)
	if err != nil {
		return nil, err
	}
	if _, _, err = kit.GitOutput(".", "检查分支名", nil, "check-ref-format", multi.Branch(p.Branch)); err != nil {
		return nil, kit.Errorf("branch", "主干分支名无效")
	}
	for _, file := range p.Checks {
		if info, err := os.Stat(file); err != nil || !info.Mode().IsRegular() {
			return nil, kit.Errorf("check", "找不到检查程序 %s", file)
		}
	}
	hookPath := from(path, "hooks/pre-receive")
	contents, err := hook(p)
	if err != nil {
		return nil, err
	}
	saved := ""
	if g != nil {
		values, err := g.ConfigAll(digestKey, true)
		if err != nil {
			return nil, err
		}
		if len(values) > 0 {
			saved = values[len(values)-1]
		}
	}
	exists, match, err := inspectHook(hookPath, contents, saved)
	if err != nil {
		return nil, err
	}
	wanted := digest(contents)
	needed := !match || saved != wanted
	if remove {
		needed = exists || saved != ""
	}
	answer := map[string]any{
		"ok": true, "dry_run": dry, "create": g == nil && !remove, "remove": remove,
		"changed": needed && !dry, "would_change": needed,
		"repository": path, "hook": hookPath, "policy": p,
	}
	if dry || remove && g == nil {
		return answer, nil
	}
	if remove {
		if exists {
			if err = os.Remove(hookPath); err != nil {
				return nil, kit.SystemError(err)
			}
		}
		_, err = g.UnsetLocalConfig(digestKey)
		return answer, err
	}
	if g == nil {
		if _, err = kit.GitAt(".", "创建 Git 裸仓库", nil, nil, "init", "--bare", "--initial-branch", p.Branch, path); err != nil {
			return nil, err
		}
		g, err = repository(path)
		if err != nil {
			return nil, err
		}
		if g == nil {
			return nil, kit.Errorf("git", "创建 Git 裸仓库失败")
		}
	}
	if needed {
		if err = os.MkdirAll(filepath.Dir(hookPath), 0755); err != nil {
			return nil, kit.SystemError(err)
		}
		if err = kit.WriteAtomic(hookPath, contents); err != nil {
			return nil, err
		}
		if err = g.SetConfig(digestKey, wanted); err != nil {
			return nil, err
		}
	}
	info, err := os.Stat(hookPath)
	if err != nil {
		return nil, kit.SystemError(err)
	}
	return answer, kit.SystemError(os.Chmod(hookPath, info.Mode().Perm()|0111))
}
