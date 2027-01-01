package main

import (
	"bytes"
	"errors"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const hookHeader = "#!/bin/sh\n# aigit-keep pre-push\n"

func hookPath(g *kit.Git) (string, error) {
	out, _, err := kit.GitOutput(g.WorkTree, "定位推送钩子", nil, "rev-parse", "--path-format=absolute", "--git-path", "hooks/pre-push")
	if err != nil {
		return "", err
	}
	path := strings.TrimSuffix(string(out), "\n")
	if !filepath.IsLocal(mustRelative(g.CommonDir, path)) && !filepath.IsLocal(mustRelative(g.WorkTree, path)) {
		return "", kit.Errorf("hooks", "外部钩子目录请先在本仓库设置本地钩子路径")
	}
	return path, nil
}

func mustRelative(base, path string) string {
	rel, err := filepath.Rel(base, path)
	if err != nil {
		return ""
	}
	return rel
}

func installHook(g *kit.Git) error {
	path, err := hookPath(g)
	if err != nil {
		return err
	}
	program, err := filepath.Abs(os.Args[0])
	if err != nil {
		return err
	}
	body := hookHeader + "exec '" + strings.ReplaceAll(program, "'", "'\\''") + "' pre-push \"$@\"\n"
	old, err := os.ReadFile(path)
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	if err == nil && !bytes.HasPrefix(old, []byte(hookHeader)) {
		backup := path + ".aigit-keep-original"
		if _, err := os.Lstat(backup); !errors.Is(err, os.ErrNotExist) {
			return kit.Errorf("hooks", "原推送钩子的备份已存在，请先核对")
		}
		if err := os.Rename(path, backup); err != nil {
			return err
		}
	}
	if err := kit.WriteAtomic(path, []byte(body)); err != nil {
		return err
	}
	return os.Chmod(path, 0755)
}

func prePush(args []string) error {
	g, err := kit.DiscoverWorktree(".")
	if err != nil {
		return err
	}
	dirs, err := g.KeepDirs()
	if err != nil {
		return err
	}
	data, err := io.ReadAll(os.Stdin)
	if err != nil {
		return err
	}
	var tips []string
	for line := range strings.SplitSeq(strings.TrimSuffix(string(data), "\n"), "\n") {
		if line == "" {
			continue
		}
		fields := strings.Fields(line)
		if len(fields) != 4 {
			return kit.Errorf("hooks", "无法核对待推引用")
		}
		if strings.Trim(fields[1], "0") != "" {
			tips = append(tips, fields[1])
		}
	}
	if len(tips) != 0 && len(dirs) != 0 {
		if err := checkHistory(g, dirs, tips...); err != nil {
			return err
		}
	}
	path, err := hookPath(g)
	if err != nil {
		return err
	}
	original := path + ".aigit-keep-original"
	info, err := os.Stat(original)
	if errors.Is(err, os.ErrNotExist) || err == nil && info.Mode()&0111 == 0 {
		return nil
	}
	if err != nil {
		return err
	}
	cmd := exec.Command(original, args...)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = bytes.NewReader(data), os.Stdout, os.Stderr
	return cmd.Run()
}
