package webkit

import (
	"fmt"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// ParseCommitLog 解析 git log --name-only -z --format=%x1e%H%x1f%s%x1f 的输出并写入缓存。
func ParseCommitLog(out string, cache map[string]Object) {
	for rec := range strings.SplitSeq(out, "\x1e") {
		id, tail, _ := strings.Cut(rec, "\x1f")
		subject, paths, ok := strings.Cut(tail, "\x1f")
		if !ok || id == "" {
			continue
		}
		names := []string{}
		total := 0
		for f := range strings.SplitSeq(paths, "\x00") {
			if name := strings.TrimLeft(f, "\n"); name != "" {
				if total < MaxFiles {
					names = append(names, name)
				}
				total++
			}
		}
		cache[id] = Object{"subject": subject, "files": names, "files_total": total}
	}
}

// LoadCommits 按需批量加载提交标题与文件列表，并淘汰不再需要的缓存项。
func LoadCommits(g *kit.Git, cache map[string]Object, wanted map[string]bool) {
	missing := map[string]bool{}
	for id := range wanted {
		if _, ok := cache[id]; !ok {
			missing[id] = true
		}
	}
	for id := range cache {
		if !wanted[id] {
			delete(cache, id)
		}
	}
	for batch := range slices.Chunk(SortedKeys(missing), 200) {
		args := []string{"log", "--no-walk=unsorted", "--ignore-missing", "--diff-merges=first-parent", "--name-only", "-z", "--format=%x1e%H%x1f%s%x1f"}
		out, err := g.Run(nil, append(args, batch...)...)
		if err != nil {
			continue
		}
		ParseCommitLog(string(out), cache)
	}
}

// MeasureDistance 计算各台机器主干与共有主干之间的领先/落后提交数，复用已有缓存。
func MeasureDistance(g *kit.Git, machines []Object, shared string, known map[string]Object) map[string]Object {
	next := map[string]Object{}
	if shared == "" {
		return next
	}
	for _, m := range machines {
		main := Str(m["main"])
		key := main + "\x00" + shared
		if _, seen := next[key]; seen || main == "" {
			continue
		}
		next[key] = known[key]
		if next[key] != nil {
			continue
		}
		out, err := g.Run(nil, "rev-list", "--left-right", "--count", main+"..."+shared)
		if err != nil {
			continue
		}
		var ahead, behind uint64
		if _, err := fmt.Sscan(string(out), &ahead, &behind); err == nil {
			next[key] = Object{"ahead": ahead, "behind": behind}
		}
	}
	return next
}

// UnsharedCommits 列出本机主干上尚未进入共有主干的提交集合。
func UnsharedCommits(g *kit.Git, shared, mainRef string) map[string]bool {
	if shared == "" {
		return nil
	}
	out, err := g.Run(nil, "rev-list", shared+".."+mainRef)
	if err != nil {
		return nil
	}
	unshared := map[string]bool{}
	for _, id := range strings.Fields(string(out)) {
		unshared[id] = true
	}
	return unshared
}
