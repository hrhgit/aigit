package main

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type classification struct {
	Class string  `json:"class"`
	By    *string `json:"by"`
}

var unknown = classification{Class: "unclassified"}

type item struct {
	label
	Kind string `json:"kind"`
	classification
}

func entry(path string, class classification) item {
	kind := "file"
	if strings.HasSuffix(path, "/") {
		kind = "dir"
	}
	return item{pathLabel(strings.TrimSuffix(path, "/")), kind, class}
}

func scan(git *kit.Git, m *matcher, private, cache string) ([]item, error) {
	dir := git.WorkTree
	args := []string{"--others", "--ignored", "--exclude-standard"}
	paths, err := lsFiles(dir, args...)
	if err != nil {
		return nil, err
	}
	folded, err := lsFiles(dir, append(args, "--directory")...)
	if err != nil {
		return nil, err
	}
	slices.Sort(folded)
	folded = slices.Compact(folded)
	var directories []string
	for i, path := range folded {
		if strings.HasSuffix(path, "/") && (i+1 == len(folded) || !strings.HasPrefix(folded[i+1], path)) {
			directories = append(directories, path)
		}
	}
	paths = append(paths, directories...)
	slices.Sort(paths)
	paths = slices.Compact(paths)
	classes, err := classify(git, m, paths, directories, private, cache)
	if err != nil {
		return nil, err
	}
	return fold(paths, classes, directories), nil
}

func classify(git *kit.Git, m *matcher, paths, dirs []string, private, cache string) ([]classification, error) {
	classes := make([]classification, len(paths))
	for i := range classes {
		classes[i] = unknown
	}
	apply := func(rules, class, by string) error {
		var pending []string
		var indices []int
		for i, path := range paths {
			if classes[i] == unknown {
				pending = append(pending, path)
				indices = append(indices, i)
			}
		}
		hits, err := m.Matches(rules, pending)
		if err != nil {
			return err
		}
		for i, match := range hits {
			if match {
				classes[indices[i]] = classification{class, &by}
			}
		}
		return nil
	}
	if err := apply(private, "private", "declared"); err != nil {
		return nil, err
	}
	keep, err := git.KeepDirs()
	if err != nil {
		return nil, err
	}
	if len(keep) > 0 {
		if err := apply(strings.Join(keep, "\n"), "keep", "config"); err != nil {
			return nil, err
		}
	}
	if err := apply(cache, "cache", "declared"); err != nil {
		return nil, err
	}
	tag := "tag"
	for _, prefix := range dirs {
		if !hasTag(filepath.Join(git.WorkTree, prefix)) {
			continue
		}
		start, _ := slices.BinarySearch(paths, prefix)
		for i := start; i < len(paths) && strings.HasPrefix(paths[i], prefix); i++ {
			if classes[i] == unknown {
				classes[i] = classification{"cache", &tag}
			}
		}
	}
	config, _, err := kit.GitOutput(git.WorkTree, "读取文件分类配置", nil, "config", "--null", "--get-regexp", `^aigit-disk\.cache$|^aigit\.generated$`)
	if err != nil {
		return nil, kit.Errorf("config", "%v", err)
	}
	rules := map[string]string{}
	for _, record := range records(config) {
		key, value, ok := strings.Cut(record, "\n")
		if ok {
			rules[key] += value + "\n"
		}
	}
	if err := apply(rules["aigit-disk.cache"], "cache", "config"); err != nil {
		return nil, err
	}
	if err := apply(rules["aigit.generated"], "generated", "config"); err != nil {
		return nil, err
	}
	markManifest(git, paths, classes)
	return classes, nil
}

func hasTag(dir string) bool {
	const signature = "Signature: 8a477f597d28d172789f06886806bc55"
	path := filepath.Join(dir, "CACHEDIR.TAG")
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() {
		return false
	}
	file, err := os.Open(path)
	if err != nil {
		return false
	}
	defer func() { _ = file.Close() }()
	buf := make([]byte, len(signature))
	_, err = io.ReadFull(file, buf)
	return err == nil && string(buf) == signature
}

// 目录概括同类别、同依据的文件。私密文件始终单列。
func fold(paths []string, classes []classification, dirs []string) []item {
	var items []item
	cursor := 0
	for _, dir := range dirs {
		for paths[cursor] != dir {
			items = append(items, entry(paths[cursor], classes[cursor]))
			cursor++
		}
		end := cursor + 1
		for end < len(paths) && strings.HasPrefix(paths[end], dir) {
			end++
		}
		children := classes[cursor+1 : end]
		summary := classes[cursor]
		if len(children) > 0 && !slices.ContainsFunc(children, func(c classification) bool { return !equalClass(c, children[0]) }) {
			summary = children[0]
		}
		collapse := len(children) == 0 || summary.Class != "private" && slices.ContainsFunc(children, func(c classification) bool { return equalClass(c, summary) })
		if collapse {
			items = append(items, entry(dir, summary))
		}
		for i, c := range children {
			if !collapse || !equalClass(c, summary) {
				items = append(items, entry(paths[cursor+1+i], c))
			}
		}
		cursor = end
	}
	for i := cursor; i < len(paths); i++ {
		items = append(items, entry(paths[i], classes[i]))
	}
	return items
}

func equalClass(a, b classification) bool {
	return a.Class == b.Class && (a.By == b.By || a.By != nil && b.By != nil && *a.By == *b.By)
}

func render(items []item, exposed []exposure) string {
	var lines []string
	if len(items) == 0 {
		lines = append(lines, "这个工作目录没有被忽略的文件。")
	}
	groups := []struct {
		class, name string
		summary     bool
	}{
		{"private", "私密", false}, {"keep", "留底", false}, {"unclassified", "未分类", false}, {"cache", "缓存", true}, {"generated", "生成物", true},
	}
	for _, g := range groups {
		var paths []string
		for _, item := range items {
			if item.Class != g.class {
				continue
			}
			path := item.text()
			if item.Kind == "dir" {
				path += "/"
			}
			if g.summary {
				paths = append(paths, path)
			} else {
				lines = append(lines, g.name+"  "+path)
			}
		}
		if len(paths) > 0 {
			lines = append(lines, fmt.Sprintf("%s（%d 项）  %s", g.name, len(paths), strings.Join(paths, "、")))
		}
	}
	if len(exposed) > 0 {
		lines = append(lines, warning(exposed))
	}
	if slices.ContainsFunc(items, func(i item) bool { return i.Class == "unclassified" }) {
		lines = append(lines, "可将未分类路径写进 .aigit/files/private 或 .aigit/files/cache。")
	}
	return strings.Join(lines, "\n")
}
