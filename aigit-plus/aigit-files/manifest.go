package main

import (
	"os"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type manifest struct {
	Format   uint32 `json:"format"`
	Worktree string `json:"worktree"`
	Files    []struct {
		Path   string `json:"path"`
		Kind   string `json:"kind"`
		Digest string `json:"digest"`
		Root   string `json:"root"`
		Owner  string `json:"owner"`
	} `json:"files"`
}

// 清单只能给绑定的工作目录提供分类依据。
func markManifest(git *kit.Git, paths []string, classes []classification) {
	file := filepath.Join(git.GitDir, "aigit-generated.json")
	info, err := os.Lstat(file)
	if err != nil || !info.Mode().IsRegular() {
		return
	}
	data, err := os.ReadFile(file)
	var m manifest
	if err != nil || kit.Decode(data, &m) != nil || m.Format != 1 {
		return
	}
	dir, err := os.Stat(m.Worktree)
	if err != nil {
		return
	}
	current, err := os.Stat(git.WorkTree)
	if err != nil || !os.SameFile(dir, current) {
		return
	}
	roots := map[string]bool{}
	for _, f := range m.Files {
		root := strings.TrimRight(f.Root, "/")
		if !roots[root] && realParents(git.WorkTree, root) {
			roots[root] = true
		}
	}
	by := "manifest"
	for i, raw := range paths {
		if classes[i] != unknown {
			continue
		}
		path := strings.TrimSuffix(raw, "/")
		for path != "" {
			if roots[path] {
				classes[i] = classification{"generated", &by}
				break
			}
			end := strings.LastIndexByte(path, '/')
			if end < 0 {
				break
			}
			path = path[:end]
		}
	}
}

func realParents(dir, root string) bool {
	if strings.Contains(root, "\\") {
		return false
	}
	parts := strings.Split(root, "/")
	for _, part := range parts {
		if part == "" || part == "." || part == ".." {
			return false
		}
	}
	for _, part := range parts[:len(parts)-1] {
		dir = filepath.Join(dir, part)
		info, err := os.Lstat(dir)
		if os.IsNotExist(err) {
			return true
		}
		if err != nil || !info.IsDir() {
			return false
		}
	}
	return true
}
