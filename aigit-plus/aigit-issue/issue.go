package main

import (
	"fmt"
	"regexp"
	"slices"
	"strings"
	"unicode"
)

type issue struct {
	Name   string   `json:"name"`
	Path   string   `json:"path"`
	Status string   `json:"status"`
	Kind   string   `json:"kind"`
	Area   string   `json:"area"`
	Seen   []string `json:"seen"`
	Old    *string  `json:"old,omitzero"`
	Title  string   `json:"title"`
	Body   string   `json:"body"`
}

func split(text string) (string, string, bool) {
	text, ok := strings.CutPrefix(strings.ReplaceAll(text, "\r\n", "\n"), "---\n")
	if !ok {
		return "", "", false
	}
	return strings.Cut(text, "\n---\n")
}
func parse(name, path, text string) (issue, string) {
	head, body, ok := split(text)
	if !ok {
		return issue{}, "开头要有 --- 包起来的字段"
	}
	fields := map[string][]string{}
	for line := range strings.SplitSeq(head, "\n") {
		k, v, ok := strings.Cut(line, ":")
		if ok && strings.TrimSpace(v) != "" {
			k = strings.TrimSpace(k)
			fields[k] = append(fields[k], strings.TrimSpace(v))
		}
	}
	first := func(k string) string {
		if len(fields[k]) == 0 {
			return ""
		}
		return fields[k][0]
	}
	i := issue{Name: name, Path: path, Status: first("status"), Kind: first("kind"), Area: first("area"), Seen: fields["seen"]}
	if i.Status == "" {
		return i, "没写 status"
	}
	if !slices.Contains([]string{"open", "fixed", "wontfix", "duplicate"}, i.Status) {
		return i, "status 要是 open、fixed、wontfix、duplicate 中的一个，现在是 " + i.Status
	}
	if i.Kind == "" {
		i.Kind = "bug"
	}
	if i.Kind != "bug" && i.Kind != "need" {
		return i, "kind 要是 bug 或 need，现在是 " + i.Kind
	}
	body, ok = strings.CutPrefix(strings.TrimLeftFunc(body, unicode.IsSpace), "# ")
	if !ok {
		return i, "字段后面要有一行 # 标题"
	}
	if i.Area == "" {
		return i, "没写 area"
	}
	i.Title, i.Body, _ = strings.Cut(body, "\n")
	i.Title, i.Body = strings.TrimSpace(i.Title), strings.TrimSpace(i.Body)
	if old := first("old"); old != "" {
		i.Old = &old
	}
	return i, ""
}
func (i issue) line() string {
	kind := ""
	if i.Kind == "need" {
		kind = " 需求"
	}
	return fmt.Sprintf("  %s  [%s%s] %s %s", i.Name, i.Status, kind, i.Area, i.Title)
}
func render(o options, seen, what string) string {
	kind := ""
	if o.kind == "need" {
		kind = "kind: need\n"
	}
	text := fmt.Sprintf("---\nstatus: open\n%sarea: %s\nseen: %s\n---\n\n# %s\n", kind, strings.TrimSpace(o.area), seen, strings.TrimSpace(o.title))
	for n, value := range []string{what, o.repro, o.impact, o.cause, o.want} {
		if v := strings.TrimSpace(value); v != "" {
			text += fmt.Sprintf("\n**%s：** %s\n", []string{"现象", "重现", "影响", "已知原因", "想要的"}[n], v)
		}
	}
	return text
}
func edit(text, seen, status, how string) (string, bool) {
	head, rest, ok := split(text)
	if !ok {
		return "", false
	}
	lines := strings.Split(head, "\n")
	at := len(lines)
	for n, l := range lines {
		if strings.HasPrefix(l, "seen:") {
			at = n + 1
		}
		if status != "" && strings.HasPrefix(l, "status:") {
			lines[n] = "status: " + status
		}
	}
	if status == "" {
		lines = slices.Insert(lines, at, "seen: "+seen)
	}
	text = "---\n" + strings.Join(lines, "\n") + "\n---\n" + rest
	if status != "" {
		text = strings.TrimRightFunc(text, unicode.IsSpace) + "\n\n**处理：** " + strings.TrimSpace(how) + "\n"
	}
	return text, true
}

var runs = regexp.MustCompile(`[\pL\pN]+`)

func words(text string) map[string]bool {
	result := map[string]bool{}
	for _, run := range runs.FindAllString(strings.ToLower(text), -1) {
		var ascii strings.Builder
		var prev rune
		for _, r := range run {
			if r < 128 {
				ascii.WriteRune(r)
				continue
			}
			if prev != 0 {
				result[string([]rune{prev, r})] = true
			}
			prev = r
		}
		if word := ascii.String(); len(word) >= 3 && strings.ContainsAny(word, "abcdefghijklmnopqrstuvwxyz") {
			result[word] = true
		}
	}
	return result
}
func similar(all []issue, name, title, area string) []issue {
	mine := words(name + " " + title)
	type match struct {
		score int
		item  issue
	}
	var hits []match
	for _, i := range all {
		theirs := words(i.Name + " " + i.Title)
		shared := 0
		for w := range mine {
			if theirs[w] {
				shared++
			}
		}
		if shared*10 >= max(1, min(len(mine), len(theirs)))*3 || i.Status == "open" && i.Area == area {
			hits = append(hits, match{shared, i})
		}
	}
	slices.SortStableFunc(hits, func(a, b match) int { return b.score - a.score })
	var result []issue
	for _, h := range hits[:min(5, len(hits))] {
		result = append(result, h.item)
	}
	return result
}
