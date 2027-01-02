package main

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"unicode/utf8"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type state struct {
	Base    string             `json:"base"`
	Reads   map[string][]view  `json:"reads"`
	Calls   map[string]call    `json:"calls"`
	Checks  map[string]history `json:"checks"`
	Written map[string]edit    `json:"written"`
	Seen    map[string]string  `json:"seen"`
	Pending []loss             `json:"pending"`
	Later   []string           `json:"later"`
	Last    string             `json:"last"`
	Reply   map[string]string  `json:"reply,omitzero" kit:"optional"`
}
type call struct {
	Main    string            `json:"main"`
	Before  map[string]string `json:"before"`
	Command string            `json:"command"`
	Sample  jsontext.Value    `json:"sample,omitzero"`
	Merge   bool              `json:"merge"`
}

func digest(text string) string { h := sha256.Sum256([]byte(text)); return hex.EncodeToString(h[:]) }
func ref(dir, name string) string {
	if name == "refs/aigit/main" {
		if g, err := kit.DiscoverLocal(dir); err == nil {
			if data, err := os.ReadFile(filepath.Join(g.CommonDir, filepath.FromSlash(name))); err == nil {
				if id := strings.TrimSpace(string(data)); kit.ValidOID(id) {
					return id
				}
			}
		}
	}
	data, err := kit.GitAt(dir, "读提交", nil, nil, "rev-parse", "--verify", "--quiet", name)
	id := strings.TrimSpace(string(data))
	if err != nil || !kit.ValidOID(id) {
		return ""
	}
	return id
}
func local(path string) bool { return filepath.IsLocal(path) && filepath.Clean(path) == path }
func content(dir, path string) (string, bool) {
	if !local(path) {
		return "", false
	}
	file := filepath.Join(dir, path)
	info, err := os.Lstat(file)
	if err != nil || !info.Mode().IsRegular() {
		return "", false
	}
	data, err := os.ReadFile(file)
	s := string(data)
	return s, err == nil && utf8.ValidString(s) && !strings.ContainsRune(s, 0)
}
func (e *event) key() string {
	key := e.Dir + "\x00" + e.Session
	if e.Actor != nil {
		key += "\x00" + *e.Actor
	}
	return digest(key)
}
func handle(e *event) (map[string]string, error) {
	var t tool
	if e.Type == "tool.start" || e.Type == "tool.end" {
		if err := kit.Decode(e.Data, &t); err != nil {
			return nil, err
		}
		if t.Call == nil || *t.Call == "" || kit.Says(t.Background) {
			return nil, nil
		}
		if len(t.Reads) == 0 && (t.Writes == nil || len(*t.Writes) == 0) && !interesting(t.Command) {
			return nil, nil
		}
	}
	file := filepath.Join(e.Repo, "aigit", "notice", e.key()+".json")
	var s state
	data, err := os.ReadFile(file)
	switch {
	case errors.Is(err, os.ErrNotExist):
		s = state{Base: ref(e.Dir, "refs/aigit/main"), Reads: map[string][]view{}, Calls: map[string]call{}, Checks: map[string]history{}, Written: map[string]edit{}}
	case err != nil:
		return nil, err
	default:
		if err := kit.Decode(data, &s); err != nil {
			return nil, err
		}
	}
	if s.Last == e.ID {
		return s.Reply, nil
	}
	if e.Type == "turn.step" && len(s.Later) == 0 {
		return nil, nil
	}
	s.Last = e.ID
	s.Reply = nil
	text := s.process(e, t)
	if text != "" {
		switch {
		case e.Type == "turn.end" || e.Type == "actor.end":
			if e.has("continue") {
				s.Reply = map[string]string{"continue": text}
			}
		case e.has("text"):
			s.Reply = map[string]string{"text": text}
		default:
			s.Later = append(s.Later, text)
		}
	}
	data, err = json.Marshal(s)
	if err != nil {
		return nil, err
	}
	return s.Reply, kit.WritePrivateAtomic(file, data)
}
func (s *state) process(e *event, t tool) string {
	switch e.Type {
	case "turn.start":
		clear(s.Calls)
		s.Later = nil
	case "tool.start":
		c := call{Before: map[string]string{}}
		if t.Command != nil && e.Cwd == e.Dir {
			c.Command = *t.Command
			c.startCommand(e.Dir)
		}
		if len(t.Reads) > 0 || t.Writes != nil && len(*t.Writes) > 0 {
			c.Main = ref(e.Dir, "refs/aigit/main")
			for _, r := range t.Reads {
				if !r.Search {
					c.capture(e.Dir, r.Path)
				}
			}
			if t.Writes != nil {
				for _, path := range *t.Writes {
					c.capture(e.Dir, path)
				}
			}
		}
		s.Calls[*t.Call] = c
	case "tool.end":
		c, ok := s.Calls[*t.Call]
		delete(s.Calls, *t.Call)
		if !ok {
			return ""
		}
		if t.Command != nil && c.Command != "" && c.Command == *t.Command {
			return s.command(e, c, t.OK)
		}
		if !kit.Says(t.OK) || c.Main == "" {
			return ""
		}
		var notes []string
		for _, r := range t.Reads {
			if !r.Search && s.remember(e.Dir, c, r) {
				if text := s.touched(e, c, r.Path); text != "" {
					notes = append(notes, text)
				}
			}
		}
		if t.Writes != nil {
			if text := s.wrote(e, c, *t.Writes, slices.Contains(t.Kind, "overwrite")); text != "" {
				notes = append(notes, text)
			}
		}
		return strings.Join(notes, "\n")
	case "turn.step":
		if e.has("text") {
			text := strings.Join(s.Later, "\n")
			s.Later = nil
			return text
		}
	case "turn.end", "actor.end":
		if e.has("continue") {
			return s.finish(e.Dir)
		}
	}
	return ""
}
func (c *call) capture(dir, path string) {
	if text, ok := content(dir, path); ok {
		c.Before[path] = digest(text)
	}
}
