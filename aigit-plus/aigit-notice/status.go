package main

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"slices"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type edit struct {
	Main   string `json:"main"`
	Hash   string `json:"hash"`
	At     int64  `json:"at"`
	Writer string `json:"writer"`
}

func fileRecord(e *event, path string) string {
	return filepath.Join(e.Repo, "aigit", "notice", "files", digest(e.Dir+"\x00"+path))
}
func (s *state) record(e *event, path, main, hash string) {
	w := edit{At: e.At, Main: main, Hash: hash, Writer: e.key()}
	s.Written[path] = w
	if data, err := json.Marshal(w); err == nil {
		_ = kit.WritePrivateAtomic(fileRecord(e, path), data)
	}
}
func writer(e *event, path string) (edit, bool) {
	var w edit
	data, err := os.ReadFile(fileRecord(e, path))
	if err != nil || kit.Decode(data, &w) != nil {
		return w, false
	}
	text, ok := content(e.Dir, path)
	return w, ok && w.Hash == digest(text)
}

type activeCard struct {
	title string
	start int64
}

func openCards(e *event) map[string]activeCard {
	if !cardsOn(e.Dir) {
		return nil
	}
	var list struct {
		Cards []struct {
			Start int64   `json:"start"`
			ID    string  `json:"id"`
			Agent *string `json:"agent"`
			Dir   string  `json:"dir"`
			State string  `json:"state"`
			Auto  bool    `json:"auto"`
			Title *string `json:"title"`
			Goal  *string `json:"goal"`
		} `json:"cards"`
	}
	if kit.Aigit(e.Dir, &list, "card", "ls", "--summary", "--json") != nil {
		return nil
	}
	result := map[string]activeCard{}
	for _, c := range list.Cards {
		if c.Agent == nil || c.Auto || c.Dir != e.Dir || c.State != "active" {
			continue
		}
		var title string
		if c.Title != nil {
			title = strings.TrimSpace(*c.Title)
		}
		if title == "" && c.Goal != nil {
			title, _, _ = strings.Cut(strings.TrimSpace(*c.Goal), "\n")
		}
		if title == "" {
			continue
		}
		id := (&event{PeerEvent: kit.PeerEvent{Dir: c.Dir, Session: *c.Agent}}).key()
		if _, seen := result[id]; seen {
			result[id] = activeCard{}
		} else {
			result[id] = activeCard{"任务卡 " + c.ID + "「" + title + "」，还没落地", c.Start}
		}
	}
	return result
}
func visible(output, path string) bool {
	for line := range strings.SplitSeq(output, "\n") {
		if line == path || line == "diff --git a/"+path+" b/"+path || len(line) > 3 && line[2] == ' ' && line[3:] == path && strings.Trim(line[:2], " MADRCU?!T") == "" {
			return true
		}
		if strings.HasPrefix(line, "\t") {
			_, name, found := strings.Cut(line, ":")
			if found && strings.TrimSpace(name) == path || strings.TrimSpace(line) == path {
				return true
			}
		}
	}
	return false
}
func (s *state) status(e *event, cmd, output string) string {
	raw, ok := git(e.Dir, "status", "--porcelain=v1", "--no-renames", "-z", "-uall")
	if !ok {
		return ""
	}
	if raw == "" {
		return s.clean(e, cmd, output)
	}
	if len(output) == 0 {
		return ""
	}
	if s.Seen == nil {
		s.Seen = map[string]string{}
	}
	var lines []string
	var open map[string]activeCard
	var paths []string
	for item := range strings.SplitSeq(raw, "\x00") {
		if len(item) > 3 && visible(output, item[3:]) {
			paths = append(paths, item[3:])
		}
	}
	if len(paths) == 0 {
		return ""
	}
	merged := mergeSources(e.Dir, paths)
	for _, path := range paths {
		if from := merged[path]; from != "" {
			if s.Seen[path] != from {
				lines = append(lines, path+" 合并时带入了"+from+"。")
				s.Seen[path] = from
			}
			continue
		}
		w, ok := writer(e, path)
		if !ok || w.Writer == e.key() || s.Seen[path] == w.Hash {
			continue
		}
		if open == nil {
			open = openCards(e)
		}
		card := open[w.Writer]
		from := card.title
		if from == "" || card.start > w.At/1000 {
			from = "来源不明"
		}
		lines = append(lines, path+" 还包含别人的改动，"+from+"。")
		s.Seen[path] = w.Hash
	}
	return strings.Join(lines, "\n")
}

// 只列当前合并确实带进来的文件。已解决且被本地改写的内容不能算给对方。
func mergeSources(dir string, paths []string) map[string]string {
	base, target := ref(dir, "HEAD"), ref(dir, "MERGE_HEAD")
	var unresolved []string
	if target == "" {
		info, ok := mergeInfo(dir)
		if !ok || info.Merging == nil {
			return nil
		}
		// 合并开始后 AIGit 的 base 已推进到目标。HEAD 仍是带入这些文件之前的提交。
		target, unresolved = *info.Merging, info.Unresolved
	} else {
		data, ok := git(dir, "diff", "--name-only", "--diff-filter=U", "-z")
		if !ok {
			return nil
		}
		unresolved = strings.Split(data, "\x00")
	}
	var ids []string
	byPath := map[string]string{}
	for _, path := range paths {
		if !slices.Contains(unresolved, path) {
			text, ok := content(dir, path)
			other, found := git(dir, "show", target+":"+path)
			if !ok || !found || text != other {
				continue
			}
		}
		id := latest(dir, base, target, path)
		if kit.ValidOID(id) {
			ids = append(ids, id)
			byPath[path] = id
		}
	}
	result := sources(dir, ids)
	for path, id := range byPath {
		byPath[path] = result[id]
	}
	return byPath
}
func (s *state) clean(e *event, cmd, output string) string {
	if !strings.HasPrefix(cmd, "git status") && !strings.HasPrefix(cmd, "aigit status") || len(s.Written) == 0 {
		return ""
	}
	main := ref(e.Dir, "refs/aigit/main")
	if main == "" || ref(e.Dir, "HEAD") != main {
		return ""
	}
	var lines []string
	for path, w := range s.Written {
		id := latest(e.Dir, w.Main, main, path)
		if !kit.ValidOID(id) {
			continue
		}
		text, ok := git(e.Dir, "show", id+":"+path)
		if !ok || digest(text) != w.Hash {
			continue
		}
		delete(s.Written, path)
		if !strings.Contains(output, id[:7]) {
			lines = append(lines, path+" 的内容已落在提交 "+id[:12]+"。")
		}
	}
	return strings.Join(lines, "\n")
}
