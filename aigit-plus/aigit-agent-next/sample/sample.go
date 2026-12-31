// Package sample 录下宿主给的真实内容当测试样例，再拿样例核对适配器。
package sample

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Sample 是一份样例：宿主给了什么，应当翻成什么，几种回答各怎样写。
type Sample struct {
	Host    string                    `json:"host"`
	Raw     jsontext.Value            `json:"raw"`
	Events  []Event                   `json:"events"`
	Settled []string                  `json:"settled,omitzero"`
	Running []string                  `json:"running,omitzero"`
	Replies map[string]jsontext.Value `json:"replies"`
}

// Event 是适配器给出的那部分。
type Event struct {
	Type  event.Type `json:"type"`
	Actor *string    `json:"actor"`
	Turn  *string    `json:"turn"`
	Can   []string   `json:"can"`
	Data  any        `json:"data"`
}

// Make 去掉私密内容，再翻一遍。
func Make(h host.Host, raw []byte, env map[string]string) (*Sample, error) {
	clean, err := h.Scrub(raw)
	if err != nil {
		return nil, err
	}
	if home := kit.HomeDir(); len(home) > 1 {
		clean = bytes.ReplaceAll(clean, []byte(home), []byte("/home/u"))
		// 宿主把路径变成目录名时，斜杠和点都写成横线。
		dashed := strings.NewReplacer("/", "-", ".", "-").Replace(home)
		clean = bytes.ReplaceAll(clean, []byte(dashed), []byte("-home-u"))
	}
	return translate(h, clean, env)
}

func translate(h host.Host, raw []byte, env map[string]string) (*Sample, error) {
	r, err := h.Read(raw, env)
	if err != nil {
		return nil, err
	}
	s := &Sample{Host: h.Name(), Raw: raw, Events: []Event{}, Replies: map[string]jsontext.Value{}}
	if r == nil {
		return s, nil
	}
	s.Settled, s.Running = r.Settled, r.Running
	for _, e := range r.Events {
		s.Events = append(s.Events, Event{e.Type, e.Actor, r.Turn, e.Can, e.Data})
		for _, can := range e.Can {
			out, err := h.Write(r, canned(r, can))
			if err != nil {
				return nil, err
			}
			s.Replies[can] = out
		}
	}
	return s, nil
}

func canned(r *host.Report, can string) host.Answer {
	switch can {
	case event.CanText:
		return host.Answer{Text: "一句话"}
	case event.CanDeny:
		return host.Answer{Deny: "不行"}
	case event.CanContinue:
		return host.Answer{Continue: "接着做"}
	}
	_, input := r.Retool(map[string]any{"command": "true"})
	return host.Answer{Rewrite: input}
}

func (s *Sample) encode() ([]byte, error) {
	line, err := json.Marshal(s, json.Deterministic(true))
	return append(line, '\n'), err
}

// Record 把一次 hook 接在它那个会话的样例后面，一个会话一个文件，一行一次。
func Record(h host.Host, dir, session string, raw []byte, env map[string]string) error {
	s, err := Make(h, raw, env)
	if err != nil {
		return err
	}
	line, err := s.encode()
	if err != nil {
		return err
	}
	f, err := os.OpenFile(filepath.Join(dir, session+".jsonl"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	_, err = f.Write(line)
	return errors.Join(err, f.Close())
}

// Read 读一个会话的样例。
func Read(file string) ([]Sample, error) {
	data, err := os.ReadFile(file)
	if err != nil {
		return nil, err
	}
	var all []Sample
	for line := range bytes.Lines(data) {
		var s Sample
		if err := json.Unmarshal(line, &s); err != nil {
			return nil, kit.Errorf("sample", "%s 不是样例：%v", file, err)
		}
		all = append(all, s)
	}
	return all, nil
}

// Replay 拿样例重新翻一遍，给出对不上的，写成 文件:行号。write 时改成现在的结果。
func Replay(hosts map[string]host.Host, files []string, write bool) ([]string, error) {
	differs := []string{}
	for _, file := range files {
		all, err := Read(file)
		if err != nil {
			return nil, err
		}
		data, err := os.ReadFile(file)
		if err != nil {
			return nil, err
		}
		old := bytes.SplitAfter(data, []byte("\n"))
		var lines []byte
		for i := range all {
			h := hosts[all[i].Host]
			if h == nil {
				return nil, kit.Errorf("unknown_host", "没有宿主 %s", all[i].Host)
			}
			now, err := translate(h, all[i].Raw, nil)
			if err != nil {
				return nil, kit.Errorf("sample", "%s:%d：%v", file, i+1, err)
			}
			line, err := now.encode()
			if err != nil {
				return nil, err
			}
			if !bytes.Equal(old[i], line) {
				differs = append(differs, fmt.Sprintf("%s:%d", file, i+1))
			}
			lines = append(lines, line...)
		}
		if write {
			if err := kit.WriteAtomic(file, lines); err != nil {
				return nil, err
			}
		}
	}
	return differs, nil
}
