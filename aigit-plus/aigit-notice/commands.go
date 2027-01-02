package main

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type history struct {
	Passed bool `json:"passed"`
	Failed bool `json:"failed"`
	Told   bool `json:"told"`
}
type location struct {
	Commit string `json:"commit"`
	Path   string `json:"path"`
	Line   int    `json:"line"`
	Name   string `json:"name"`
}
type answer struct {
	OK        bool           `json:"ok"`
	V         int            `json:"v"`
	Sample    jsontext.Value `json:"sample"`
	Tree      string         `json:"tree" kit:"default"`
	Cause     string         `json:"cause" kit:"default"`
	Interface *location      `json:"interface"`
	Commits   []string       `json:"commits" kit:"optional"`
}

func ask(dir string, req fields, result any, args ...string) bool {
	data, err := json.Marshal(req)
	if err != nil {
		return false
	}
	cmd := kit.Command(dir, "", args...)
	cmd.Stdin = bytes.NewReader(data)
	out, err := cmd.Output()
	return err == nil && kit.Decode(out, result) == nil
}
func testCommand(cmd string) string {
	return strings.TrimPrefix(strings.TrimSpace(cmd), "aigit run -- ")
}
func cause(dir, cmd string, sample jsontext.Value, output string, passed bool) answer {
	req := fields{"v": 1, "command": testCommand(cmd)}
	if sample != nil {
		req["sample"] = sample
		req["output"] = output
		req["passed"] = passed
	}
	var a answer
	if !ask(dir, req, &a, "test", "cause", "--json") || !a.OK || a.V != 1 {
		return answer{}
	}
	return a
}
func kind(cmd string) string {
	if strings.ContainsAny(cmd, ";|&<>\n\r$'\"\\()`") {
		return ""
	}
	words := strings.Fields(testCommand(cmd))
	if len(words) < 2 {
		return ""
	}
	switch words[0] + " " + words[1] {
	case "git status", "git diff", "aigit status", "aigit diff":
		return "status"
	case "git merge", "aigit merge":
		return "merge"
	case "go test", "go build", "cargo build", "cargo check", "cargo nextest", "cargo test", "cargo clippy":
		return "test"
	}
	return ""
}
func interesting(cmd *string) bool { return cmd != nil && kind(*cmd) != "" }
func (c *call) startCommand(dir string) {
	switch kind(c.Command) {
	case "test":
		c.Sample = cause(dir, c.Command, nil, "", false).Sample
	case "merge":
		if strings.HasPrefix(c.Command, "git ") {
			c.Merge = ref(dir, "MERGE_HEAD") == ""
			c.Main = ref(dir, "HEAD")
		} else if info, ok := mergeInfo(dir); ok {
			c.Merge = info.Merging == nil
			c.Main = info.Base
		}
	}
}
func (e *event) output() (string, bool) {
	if e.With == nil || e.With.Output == nil {
		return "", false
	}
	raw := *e.With.Output
	if !strings.HasPrefix(e.Session, "dsh/") {
		return raw, true
	}
	var text string
	if kit.Decode([]byte(raw), &text) == nil {
		return text, true
	}
	var blocks []struct {
		Type string `json:"type"`
		Text string `json:"text"`
	}
	if kit.Decode([]byte(raw), &blocks) != nil {
		return "", false
	}
	var lines []string
	for _, b := range blocks {
		if b.Type != "text" {
			return "", false
		}
		lines = append(lines, b.Text)
	}
	text = strings.Join(lines, "\n")
	// DSH 将退出状态放在 JSON 行流后，独占一个方括号字段。只取完整对象的部分，
	// 包是否都结束仍由测试插件判断。
	if end := strings.LastIndex(text, "\n["); end > 0 && strings.HasPrefix(text, "{") && strings.HasSuffix(text, "]") && !strings.Contains(text[end+1:], "\n") {
		text = text[:end]
	}
	return text, true
}
func cargoBuildFailed(output string) bool {
	for line := range strings.Lines(output) {
		if !strings.HasPrefix(strings.TrimSpace(line), "{") {
			continue
		}
		var item struct {
			Reason  string `json:"reason"`
			Success *bool  `json:"success"`
		}
		if json.Unmarshal([]byte(line), &item) == nil && item.Reason == "build-finished" {
			return item.Success != nil && !*item.Success
		}
	}
	return false
}

func (s *state) command(e *event, c call, ok *bool) string {
	if c.Merge {
		return c.conflict(e.Dir)
	}
	output, known := e.output()
	switch kind(c.Command) {
	case "test":
		if ok == nil && known && strings.HasPrefix(testCommand(c.Command), "cargo ") && cargoBuildFailed(output) {
			ok = new(false)
		}
		if ok != nil && c.Sample.Kind() == '{' && (known || *ok) {
			return s.failure(e.Dir, c.Command, *ok, cause(e.Dir, c.Command, c.Sample, output, *ok))
		}
	case "status":
		if kit.Says(ok) && known {
			return s.status(e, c.Command, output)
		}
	}
	return ""
}
func (s *state) failure(dir, cmd string, passed bool, a answer) string {
	if !kit.ValidOID(a.Tree) || a.Cause == "" {
		return ""
	}
	key := digest(cmd + "\x00" + a.Tree)
	h := s.Checks[key]
	h.Passed = h.Passed || passed
	h.Failed = h.Failed || !passed
	defer func() { s.Checks[key] = h }()
	if passed {
		return ""
	}
	if h.Passed && h.Failed && !h.Told {
		h.Told = true
		return "同一条命令在这份内容上曾经通过，这次失败了。"
	}
	if a.Cause != "disjoint" && a.Cause != "inherited" {
		return ""
	}
	if at := a.Interface; at != nil && at.Line > 0 && local(at.Path) && at.Name != "" {
		if from := sources(dir, []string{at.Commit})[at.Commit]; from != "" {
			return fmt.Sprintf("报错指向 %s:%d，%s 改了 %s 的参数。", at.Path, at.Line, from, at.Name)
		}
	}
	if a.Cause == "disjoint" {
		return "这个目录的改动都在失败的包和它们的依赖之外。"
	}
	origins := sources(dir, a.Commits)
	var lines []string
	for _, id := range a.Commits {
		if origins[id] == "" {
			return ""
		}
		lines = append(lines, origins[id])
	}
	if len(lines) > 0 {
		return "主干上也有这些失败，已对到" + strings.Join(lines, "、") + "。"
	}
	return ""
}
