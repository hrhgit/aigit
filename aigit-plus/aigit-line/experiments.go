package main

import (
	"encoding/json/v2"
	"fmt"
	"maps"
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const prefix = "refs/aigit-line/try/"

type meta struct {
	Base        string  `json:"base"`
	Dir         string  `json:"dir"`
	DirID       string  `json:"dir_id"`
	Session     *string `json:"session" kit:"nullable"`
	Description *string `json:"description" kit:"nullable"`
	Result      *string `json:"result" kit:"nullable"`
}
type version struct {
	Number uint64 `json:"number"`
	Commit string `json:"commit"`
	Tree   string `json:"tree"`
	Time   int64  `json:"time"`
	meta   `json:",inline"`
}
type experiment struct {
	ID       string             `json:"id"`
	Versions map[uint64]version `json:"versions"`
	Selected *string            `json:"selected"`
	Outcome  *string            `json:"outcome"`
	warned   map[string]string
}

func (e *experiment) ref(kind string) string { return prefix + e.ID + "/" + kind }
func (e *experiment) hold() string           { return "aigit-line-try-" + e.ID }
func (e *experiment) first() version         { return e.Versions[0] }
func (e *experiment) last() version {
	var n uint64
	for key := range e.Versions {
		n = max(n, key)
	}
	return e.Versions[n]
}
func activeRef(dir string) string { return "refs/aigit-line/active/" + dir }
func value(text *string) string {
	if text == nil {
		return ""
	}
	return *text
}
func (r *repo) experiments() ([]*experiment, error) {
	format := "--format=%(refname)%00%(objectname)%00%(tree)%00%(committerdate:unix)%00%(trailers:key=Aigit-Line-Meta,valueonly,unfold)%00"
	data, err := r.Run(nil, "for-each-ref", format, prefix)
	if err != nil || len(data) == 0 {
		return nil, err
	}
	fields := strings.Split(strings.TrimSuffix(string(data), "\x00\n"), "\x00")
	if len(fields)%5 != 0 {
		return nil, kit.Errorf("format", "无法读取实验引用")
	}
	items := map[string]*experiment{}
	for row := range slices.Chunk(fields, 5) {
		ref, ok := strings.CutPrefix(strings.TrimLeft(row[0], "\n"), prefix)
		id, kind, has := strings.Cut(ref, "/")
		if !ok || !has {
			return nil, kit.Errorf("format", "无法读取实验引用名称")
		}
		e := items[id]
		if e == nil {
			e = &experiment{ID: id, Versions: map[uint64]version{}, warned: map[string]string{}}
			items[id] = e
		}
		commit := row[1]
		switch kind {
		case "selected":
			e.Selected = &commit
		case "ended-land", "ended-none":
			outcome := "none"
			if kind == "ended-land" {
				outcome = "chosen"
			}
			e.Outcome = &outcome
		case "warn-stale", "warn-missing":
			e.warned[kind] = commit
		default:
			n, err := strconv.ParseUint(kind, 10, 64)
			if err != nil {
				return nil, kit.Errorf("format", "未知实验引用 %s", kind)
			}
			t, err := strconv.ParseInt(row[3], 10, 64)
			if err != nil {
				return nil, kit.Errorf("format", "实验提交时间无效")
			}
			var m meta
			if err := kit.Decode([]byte(row[4]), &m); err != nil {
				return nil, err
			}
			e.Versions[n] = version{n, commit, row[2], t, m}
		}
	}
	var all []*experiment
	for _, id := range slices.Sorted(maps.Keys(items)) {
		e := items[id]
		if _, ok := e.Versions[0]; !ok {
			return nil, kit.Errorf("format", "实验缺少第 0 版")
		}
		all = append(all, e)
	}
	return all, nil
}
func (r *repo) update(commands string) error {
	_, err := r.Run([]byte(commands), "update-ref", "--stdin")
	return err
}
func (w *work) versionCommit(number uint64, dir string, description, result *string) (string, error) {
	m := meta{w.base, w.root, dir, w.session, description, result}
	data, err := json.Marshal(m)
	if err != nil {
		return "", err
	}
	topic := description
	if result != nil {
		topic = result
	}
	subject, _, _ := strings.Cut(value(topic), "\n")
	message := fmt.Sprintf("实验第 %d 版 %s\n\nAigit-Line-Meta: %s\n", number, strings.TrimSuffix(subject, "\r"), data)
	return w.commitTree(w.tree, w.base, message)
}
func (w *work) appendVersion(e *experiment, result *string) (uint64, error) {
	n := e.last().Number + 1
	commit, err := w.versionCommit(n, e.first().DirID, nil, result)
	if err != nil {
		return 0, err
	}
	return n, w.update(fmt.Sprintf("create %s %s\n", e.ref(fmt.Sprint(n)), commit))
}
func (r *repo) finish(e *experiment, kind, commit string) error {
	start := e.first()
	return r.update(fmt.Sprintf("create %s %s\ndelete %s %s\n", e.ref(kind), commit, activeRef(start.DirID), start.Commit))
}
func (r *repo) list(all []*experiment) {
	var lines []string
	for _, e := range all {
		m := e.first()
		state := "进行中"
		if e.Outcome != nil {
			state = "未采用"
			if *e.Outcome == "chosen" {
				state = "已采用"
			}
		}
		lines = append(lines, fmt.Sprintf("%s  %s  %s  %s", e.ID, state, m.Dir, value(m.Description)))
		for _, n := range slices.Sorted(maps.Keys(e.Versions)) {
			v := e.Versions[n]
			lines = append(lines, fmt.Sprintf("  第 %d 版  %s  %s", n, v.Commit, value(v.Result)))
		}
	}
	if len(lines) == 0 {
		lines = append(lines, "没有实验")
	}
	r.app.Say(map[string]any{"ok": true, "experiments": all}, strings.Join(lines, "\n"))
}
