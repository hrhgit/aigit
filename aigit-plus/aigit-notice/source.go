package main

import (
	"fmt"
	"slices"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func git(dir string, args ...string) (string, bool) {
	out, err := kit.GitAt(dir, "核对附注", []string{"GIT_LITERAL_PATHSPECS=1"}, nil, args...)
	return string(out), err == nil
}
func cardsOn(dir string) bool {
	g, err := kit.Discover(dir)
	if err != nil {
		return false
	}
	entries, err := g.ConfigRegexp(`^aigit-agent\.origin\.card$`, false)
	return err == nil && len(entries) > 0 && entries[len(entries)-1].Value == "v1"
}

// 一批提交只查一次。只采用提交标题或卡的公开标题，不展示会话和提交尾注。
func sources(dir string, ids []string) map[string]string {
	return otherSources(dir, ids, "")
}
func otherSources(dir string, ids []string, exclude string) map[string]string {
	result := map[string]string{}
	var commits []string
	for _, id := range ids {
		if kit.ValidOID(id) && !slices.Contains(commits, id) {
			commits = append(commits, id)
		}
	}
	if len(commits) == 0 {
		return result
	}
	data, ok := git(dir, append([]string{"log", "--no-walk", "--format=%H%x00%s%x00%(trailers:key=Aigit-Agent,valueonly)", "-z"}, commits...)...)
	if !ok {
		return result
	}
	parts := strings.Split(data, "\x00")
	for len(parts) >= 3 {
		id, title, agent := parts[0], parts[1], strings.TrimSpace(parts[2])
		parts = parts[3:]
		if exclude != "" && exclude == agent {
			continue
		}
		if kit.ValidOID(id) && title != "" {
			result[id] = fmt.Sprintf("提交 %s「%s」", id[:12], title)
		}
	}
	if !cardsOn(dir) {
		return result
	}
	var answer struct {
		OK       bool `json:"ok"`
		Protocol int  `json:"protocol"`
		Commits  map[string]struct {
			Name string `json:"name"`
			Text string `json:"text"`
		} `json:"commits"`
	}
	if ask(dir, fields{"protocol": 1, "commits": commits}, &answer, "card", "agent-origin", "--json") && answer.OK && answer.Protocol == 1 {
		for id, c := range answer.Commits {
			if result[id] != "" && c.Name != "" && c.Text != "" {
				result[id] = fmt.Sprintf("%s「%s」落地 %s", c.Name, c.Text, id[:12])
			}
		}
	}
	return result
}

// 撤回提交由撤回者创建。先前作者已经收到对应的撤回通知，不再把撤回提交报成同伴改动。
func revertedBy(dir, commit, agent string) bool {
	if !kit.ValidOID(commit) || agent == "" {
		return false
	}
	data, ok := git(dir, "show", "-s", "--format=%H%x00%(trailers:key=Aigit-Agent,valueonly)%x00%(trailers:key=Aigit-Revert,valueonly)%x00%(trailers:key=Aigit-Rollback,valueonly)", commit)
	if !ok {
		return false
	}
	fields := strings.Split(strings.TrimSpace(data), "\x00")
	if len(fields) < 4 || fields[1] == agent {
		return false
	}
	for _, target := range strings.Fields(fields[2] + " " + fields[3]) {
		if !kit.ValidOID(target) {
			continue
		}
		original, ok := git(dir, "show", "-s", "--format=%(trailers:key=Aigit-Agent,valueonly)", target)
		if ok && strings.TrimSpace(original) == agent {
			return true
		}
	}
	return false
}
func latest(dir, base, target, path string) string {
	if !kit.ValidOID(base) || !kit.ValidOID(target) || base == target || !local(path) {
		return ""
	}
	line, ok := git(dir, "log", "--first-parent", "-1", "--format=%H", base+".."+target, "--", path)
	if ok {
		return strings.TrimSpace(line)
	}
	return ""
}

type mergeState struct {
	Base       string   `json:"base"`
	Merging    *string  `json:"merging" kit:"nullable"`
	Unresolved []string `json:"unresolved"`
}

func mergeInfo(dir string) (mergeState, bool) {
	var m mergeState
	err := kit.Aigit(dir, &m, "status", "--json")
	return m, err == nil
}
func (c call) conflict(dir string) string {
	var paths []string
	var target string
	if strings.HasPrefix(c.Command, "git ") {
		target = ref(dir, "MERGE_HEAD")
		if target == "" {
			return ""
		}
		files, ok := git(dir, "diff", "--name-only", "--diff-filter=U", "-z")
		if !ok {
			return ""
		}
		paths = strings.Split(strings.TrimSuffix(files, "\x00"), "\x00")
	} else {
		m, ok := mergeInfo(dir)
		if !ok || m.Merging == nil {
			return ""
		}
		paths = m.Unresolved
		target = *m.Merging
	}
	var ids []string
	for _, path := range paths {
		ids = append(ids, latest(dir, c.Main, target, path))
	}
	origins := sources(dir, ids)
	var lines []string
	for i, id := range ids {
		if origins[id] != "" {
			lines = append(lines, paths[i]+" 合并冲突，对方的改动来自"+origins[id]+"。")
		}
	}
	return strings.Join(lines, "\n")
}
