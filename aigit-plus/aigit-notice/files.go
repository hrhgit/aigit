package main

import (
	"fmt"
	"regexp"
	"strconv"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type view struct {
	Main string `json:"main"`
	From int    `json:"from"`
	To   int    `json:"to"`
}
type loss struct {
	Path   string `json:"path"`
	Commit string `json:"commit"`
	Row    int    `json:"row"`
	Text   string `json:"text"`
	Source string `json:"source"`
}

func (l loss) note() string {
	return fmt.Sprintf("%s:%d 被整份写入盖掉了 %q，来自%s，可用 git show %s:%s 查看。", l.Path, l.Row, l.Text, l.Source, l.Commit, l.Path)
}
func (s *state) finish(dir string) string {
	var notes []string
	files := map[string]string{}
	for _, l := range s.Pending {
		text, ok := files[l.Path]
		if !ok {
			text, ok = content(dir, l.Path)
			if !ok {
				continue
			}
			files[l.Path] = text
		}
		if !hasLine(text, l.Text) {
			notes = append(notes, l.note())
		}
	}
	s.Pending = nil
	return strings.Join(notes, "\n")
}
func hasLine(text, line string) bool { return strings.Contains("\n"+text+"\n", "\n"+line+"\n") }
func (s *state) remember(dir string, c call, r read) bool {
	text, ok := content(dir, r.Path)
	if !ok || digest(text) != c.Before[r.Path] {
		return false
	}
	original, ok := git(dir, "show", c.Main+":"+r.Path)
	if !ok || original != text {
		return false
	}
	from, to := max(1, r.From), r.To
	if to == 0 {
		to = strings.Count(strings.TrimSuffix(text, "\n"), "\n") + 1
	}
	if to < from {
		return false
	}
	var keep []view
	for _, v := range s.Reads[r.Path] {
		if v.From < from || v.To > to {
			keep = append(keep, v)
		}
	}
	s.Reads[r.Path] = append(keep, view{c.Main, from, to})
	return true
}

// 调用方已核对读取或写入前的内容确实来自 c.Main。
func (s *state) touched(e *event, c call, path string) string {
	if s.Base == "" {
		return ""
	}
	w, hasWriter := writer(e, path)
	if hasWriter && w.Writer == e.key() {
		return ""
	}
	id := latest(e.Dir, s.Base, c.Main, path)
	key := w.Hash
	from := ""
	if id != "" {
		key = id
		if revertedBy(e.Dir, id, e.Session) {
			return ""
		}
		from = otherSources(e.Dir, []string{id}, e.Session)[id]
	}
	if key == "" || s.Seen[path] == key {
		return ""
	}
	if from == "" && hasWriter {
		if open := openCards(e); open != nil {
			card := open[w.Writer]
			if card.title != "" && card.start <= w.At/1000 {
				from = card.title
			}
		}
	}
	if from == "" {
		from = "来源不明"
	}
	if s.Seen == nil {
		s.Seen = map[string]string{}
	}
	s.Seen[path] = key
	return fmt.Sprintf("%s 的改动来自%s。", path, from)
}

type hunk struct{ old, count, row, added int }

var header = regexp.MustCompile(`(?m)^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@`)

func changes(dir, base, main, path string) []hunk {
	if base == main || base == "" {
		return nil
	}
	data, ok := git(dir, "diff", "--no-ext-diff", "--no-textconv", "--no-renames", "-U0", base, main, "--", path)
	if !ok {
		return nil
	}
	num := func(s string) int {
		if s == "" {
			return 1
		}
		n, _ := strconv.Atoi(s)
		return n
	}
	var result []hunk
	for _, m := range header.FindAllStringSubmatch(data, -1) {
		result = append(result, hunk{num(m[1]), num(m[2]), num(m[3]), num(m[4])})
	}
	return result
}

// 将新行号映回读时的行号。中间新增、改写的行没有对应的旧行号。
func reviewed(views []view, diffs map[string][]hunk, row int) bool {
	for _, v := range views {
		old := row
		for _, h := range diffs[v.Main] {
			if row < h.row {
				break
			}
			if row < h.row+h.added {
				old = 0
				break
			}
			if h.added > 0 || row > h.row {
				old += h.count - h.added
			}
		}
		if v.From <= old && old <= v.To {
			return true
		}
	}
	return false
}
func readDiffs(dir, path, main string, views []view) map[string][]hunk {
	diffs := map[string][]hunk{}
	for _, v := range views {
		if _, ok := diffs[v.Main]; !ok {
			diffs[v.Main] = changes(dir, v.Main, main, path)
		}
	}
	return diffs
}
func (s *state) stale(dir, path, main string, diffs map[string][]hunk) string {
	views := s.Reads[path]
	for i, v := range views {
		for _, h := range diffs[v.Main] {
			start, end := max(v.From, h.old), min(v.To, h.old+h.count-1)
			if start > end {
				continue
			}
			if reviewed(views[i+1:], diffs, h.row+start-h.old) {
				continue
			}
			id := latest(dir, v.Main, main, path)
			from := sources(dir, []string{id})[id]
			if from == "" {
				continue
			}
			span := strconv.Itoa(start)
			if start != end {
				span += "–" + strconv.Itoa(end)
			}
			return fmt.Sprintf("%s 读过的第 %s 行已被主干更新，文件最后一次改动来自%s。", path, span, from)
		}
	}
	return ""
}

// 一次跟进可能跨过几次落地。按主干逐行查找，不能全算在最后一个人头上。
func (s *state) missing(e *event, path, main, before, after string, diffs map[string][]hunk) []loss {
	rows := strings.Split(before, "\n")
	wanted := map[int]string{}
	if _, ok := diffs[s.Base]; !ok {
		diffs[s.Base] = changes(e.Dir, s.Base, main, path)
	}
	remaining := map[string]bool{}
	for line := range strings.SplitSeq(after, "\n") {
		remaining[line] = true
	}
	for _, h := range diffs[s.Base] {
		for i := h.row; i < h.row+h.added && i <= len(rows); i++ {
			line := rows[i-1]
			if strings.TrimSpace(line) != "" && !reviewed(s.Reads[path], diffs, i) && !remaining[line] {
				wanted[i] = line
			}
		}
	}
	if len(wanted) == 0 {
		return nil
	}
	out, ok := git(e.Dir, "blame", "--first-parent", "--line-porcelain", main, "--", path)
	if !ok {
		return nil
	}
	var found []loss
	var ids []string
	id := ""
	row := 0
	for l := range strings.SplitSeq(out, "\n") {
		if strings.HasPrefix(l, "\t") {
			row++
			if wanted[row] != "" && l[1:] == wanted[row] && kit.ValidOID(id) {
				found = append(found, loss{Path: path, Commit: id, Row: row, Text: l[1:]})
				ids = append(ids, id)
			}
			id = ""
		} else if id == "" {
			id, _, _ = strings.Cut(l, " ")
		}
	}
	origins := otherSources(e.Dir, ids, e.Session)
	var result []loss
	for _, l := range found {
		l.Source = origins[l.Commit]
		if l.Source == "" {
			continue
		}
		result = append(result, l)
	}
	return result
}
func (s *state) wrote(e *event, c call, paths []string, whole bool) string {
	var notes []string
	for _, path := range paths {
		after, ok := content(e.Dir, path)
		if !ok {
			continue
		}
		hash := digest(after)
		if hash == c.Before[path] {
			continue
		}
		s.record(e, path, c.Main, hash)
		if len(s.Reads[path]) == 0 && s.Base == c.Main {
			continue
		}
		before, ok := git(e.Dir, "show", c.Main+":"+path)
		if !ok || digest(before) != c.Before[path] {
			continue
		}
		diffs := readDiffs(e.Dir, path, c.Main, s.Reads[path])
		var lost []loss
		if whole {
			lost = s.missing(e, path, c.Main, before, after, diffs)
		}
		if len(lost) > 0 {
			for _, l := range lost {
				notes = append(notes, l.note())
			}
			s.Pending = append(s.Pending, lost...)
		} else if text := s.stale(e.Dir, path, c.Main, diffs); text != "" {
			notes = append(notes, text)
		}
		delete(s.Reads, path)
	}
	return strings.Join(notes, "\n")
}
