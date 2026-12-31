package main

import (
	"fmt"
	"maps"
	"path"
	"path/filepath"
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type entry struct {
	Commit      string        `json:"commit"`
	Time        int64         `json:"time"`
	Title       string        `json:"title"`
	Change      *string       `json:"change"`
	Session     *string       `json:"session"`
	Files       int           `json:"files"`
	OtherDirs   []string      `json:"other_dirs"`
	Experiments []alternative `json:"experiments"`
}
type alternative struct {
	Experiment string  `json:"experiment"`
	Number     uint64  `json:"number"`
	Commit     string  `json:"commit"`
	Result     *string `json:"result"`
	Outcome    string  `json:"outcome"`
}

func records(data []byte) []string {
	var out []string
	for s := range strings.SplitSeq(string(data), "\x00") {
		if s != "" {
			out = append(out, display(s))
		}
	}
	return out
}
func (r *repo) changed(commit string) ([]string, error) {
	out, err := r.Run(nil, "diff-tree", "--diff-merges=first-parent", "--root", "-r", "-z", "--name-only", "--no-renames", "--no-commit-id", commit, "--")
	return records(out), err
}
func (r *repo) history(path string, limit uint64) error {
	scope, err := r.scope(path)
	if err != nil {
		return err
	}
	args := []string{"log", "--first-parent", "--max-count", fmt.Sprint(limit), "--format=%H%x00%ct%x00%s%x00%B", "-z", "refs/aigit/main", "--"}
	if scope != "" {
		args = append(args, scope)
	}
	data, _, err := r.WorkGit(r.root, "读取主干目录线", []string{"GIT_LITERAL_PATHSPECS=1"}, nil, args...)
	if err != nil {
		return err
	}
	fields := strings.Split(strings.TrimSuffix(string(data), "\x00"), "\x00")
	var versions [][2]string
	for row := range slices.Chunk(fields, 4) {
		if len(row) == 4 {
			versions = append(versions, [2]string{row[0], ""})
		}
	}
	files, err := r.DiffNamesBatch(versions)
	if err != nil {
		return err
	}
	var entries []entry
	for row := range slices.Chunk(fields, 4) {
		if len(row) < 4 {
			break
		}
		time, err := strconv.ParseInt(row[1], 10, 64)
		if err != nil {
			return kit.Errorf("git", "无法读取提交时间")
		}
		e := entry{Commit: row[0], Time: time, Title: display(row[2])}
		if ids := kit.Trailers(display(row[3]), "Aigit-Change"); len(ids) > 0 {
			e.Change = &ids[0]
		}
		paths := files[len(entries)]
		for _, name := range paths {
			if inScope(name, scope) {
				e.Files++
			}
		}
		e.OtherDirs = otherDirs(paths, scope)
		entries = append(entries, e)
	}
	if err := r.fillSessions(entries); err != nil {
		return err
	}
	anchors := map[string][]alternative{}
	if limit != 0 {
		anchors, err = r.alternatives(scope)
		if err != nil {
			return err
		}
	}
	for n := range entries {
		e := &entries[n]
		e.Experiments = anchors[e.Commit]
		delete(anchors, e.Commit)
	}
	r.app.Say(map[string]any{"ok": true, "path": filepath.FromSlash(scope), "entries": entries, "experiment_anchors": anchors}, render(entries, anchors))
	return nil
}
func render(entries []entry, anchors map[string][]alternative) string {
	var lines []string
	add := func(list []alternative) {
		for _, v := range list {
			lines = append(lines, fmt.Sprintf("  实验 %s 第 %d 版  %s  未采用  %s", v.Experiment, v.Number, v.Commit, value(v.Result)))
		}
	}
	show := func(text *string) string {
		if text == nil {
			return "未知"
		}
		return *text
	}
	for _, e := range entries {
		lines = append(lines, fmt.Sprintf("%s  %d  %s  改动 %s  会话 %s  %d 个文件  其他目录 %s", e.Commit, e.Time, e.Title, show(e.Change), show(e.Session), e.Files, strings.Join(e.OtherDirs, "、")))
		add(e.Experiments)
	}
	for _, key := range slices.Sorted(maps.Keys(anchors)) {
		lines = append(lines, "实验起点 "+key)
		add(anchors[key])
	}
	if len(lines) == 0 {
		return "这条目录线还没有提交"
	}
	return strings.Join(lines, "\n")
}
func otherDirs(paths []string, scope string) []string {
	if slices.Contains(paths, scope) {
		scope = path.Dir(scope)
		if scope == "." {
			scope = ""
		}
	}
	depth := 0
	if scope != "" {
		depth = strings.Count(scope, "/") + 1
	}
	dirs := map[string]bool{}
	for _, name := range paths {
		if inScope(name, scope) {
			continue
		}
		parts := strings.Split(path.Dir(name), "/")
		dirs[strings.Join(parts[:min(depth, len(parts))], "/")] = true
	}
	return slices.Sorted(maps.Keys(dirs))
}
func (r *repo) fillSessions(entries []entry) error {
	ids := map[string]bool{}
	for _, e := range entries {
		if e.Change != nil {
			ids[*e.Change] = true
		}
	}
	sessions := map[string]*string{}
	for chunk := range slices.Chunk(slices.Sorted(maps.Keys(ids)), 1000) {
		var result struct {
			Changes []struct {
				ID  string `json:"id"`
				Who *struct {
					Agent *string `json:"agent"`
				} `json:"who"`
			} `json:"changes"`
		}
		if err := kit.Request(r.root, map[string]any{"op": "changes", "ids": chunk}, &result); err != nil {
			return err
		}
		for _, row := range result.Changes {
			if row.Who != nil {
				sessions[row.ID] = row.Who.Agent
			}
		}
	}
	for n := range entries {
		if entries[n].Change != nil {
			entries[n].Session = sessions[*entries[n].Change]
		}
	}
	return nil
}
func (r *repo) alternatives(scope string) (map[string][]alternative, error) {
	all, err := r.experiments()
	if err != nil {
		return nil, err
	}
	anchors := map[string][]alternative{}
	for _, e := range all {
		if e.Outcome == nil {
			continue
		}
		start := e.first()
		for _, n := range slices.Sorted(maps.Keys(e.Versions)) {
			v := e.Versions[n]
			if n == 0 || *e.Outcome == "chosen" && value(e.Selected) == v.Commit {
				continue
			}
			args := []string{"diff", "--quiet", "--no-ext-diff", start.Tree, v.Tree, "--"}
			if scope != "" {
				args = append(args, scope)
			}
			_, code, err := r.WorkGit(r.root, "比较实验版本", []string{"GIT_LITERAL_PATHSPECS=1"}, nil, args...)
			if code == 1 {
				anchors[start.Base] = append(anchors[start.Base], alternative{e.ID, n, v.Commit, v.Result, "not_selected"})
			} else if err != nil {
				return nil, err
			}
		}
	}
	return anchors, nil
}
