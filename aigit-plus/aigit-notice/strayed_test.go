package main

import (
	"bufio"
	"encoding/json/v2"
	"fmt"
	"io"
	"path/filepath"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// seat 替底座和插件说一条事件，记下它要送的话。
func (s *scene) seat(e fields, gone bool) []kit.Say {
	s.t.Helper()
	down, in := io.Pipe()
	out, up := io.Pipe()
	done := make(chan error, 1)
	go func() {
		err := plugin.Serve(down, up)
		_ = up.Close()
		done <- err
	}()
	write := func(value any) {
		data, err := json.Marshal(value)
		if err == nil {
			_, err = in.Write(append(data, '\n'))
		}
		if err != nil {
			s.t.Fatal(err)
		}
	}
	lines := bufio.NewReader(out)
	s.n++
	e["v"], e["id"], e["at"], e["seq"], e["session"], e["repo"] = 1, fmt.Sprint("e", s.n), 1, s.n, s.session, s.repo
	e["cwd"], e["can"], e["type"] = e["dir"], []string{"text"}, "tool.end"
	go func() {
		write(fields{"hello": fields{"v": 1, "repo": s.repo}})
		write(fields{"n": 1, "answer": true, "event": e})
	}()
	var said []kit.Say
	for {
		line, err := lines.ReadBytes('\n')
		if err != nil {
			s.t.Fatal(err, <-done)
		}
		var got struct {
			N     uint64  `json:"n" kit:"default"`
			Error string  `json:"error" kit:"default"`
			Op    string  `json:"op" kit:"default"`
			ID    string  `json:"id" kit:"default"`
			Args  kit.Say `json:"args" kit:"optional"`
		}
		if err := json.Unmarshal(line, &got); err != nil {
			s.t.Fatal(err)
		}
		if got.Op == "" {
			if got.Error != "" || got.N != 1 {
				s.t.Fatalf("%s", line)
			}
			break
		}
		if gone && got.Args.Actor != nil {
			write(fields{"id": got.ID, "ok": false, "error": "no_actor", "message": ""})
			continue
		}
		said = append(said, got.Args)
		write(fields{"id": got.ID, "ok": true, "data": fields{}})
	}
	_ = in.Close()
	if err := <-done; err != nil {
		s.t.Fatal(err)
	}
	return said
}

func TestStrayedIntoMainCheckout(t *testing.T) {
	s := setup(t)
	main := filepath.Dir(s.repo)
	many := make([]string, 10)
	for i := range many {
		many[i] = filepath.Join(main, fmt.Sprintf("g%d", i))
	}
	s.Write(filepath.Join(main, "new", "deep", "f"), "x")
	child := "sub"
	for name, c := range map[string]struct {
		dir    string
		actor  *string
		writes []string
		ok     bool
		want   []string
		to     *string
	}{
		"主检出":     {s.Dir, nil, []string{"f", filepath.Join(main, "f")}, true, []string{" f ", main, s.Dir}, nil},
		"新建的目录":   {s.Dir, nil, []string{filepath.Join(main, "new", "deep", "f")}, true, []string{"new/deep/f"}, nil},
		"很多文件":    {s.Dir, nil, many, true, []string{"g7", "等 10 个"}, nil},
		"子 agent": {s.Dir, &child, []string{filepath.Join(main, "f")}, true, []string{"f"}, &child},
		"别的工作目录":  {s.Dir, nil, []string{filepath.Join(s.peer, "f")}, true, nil, nil},
		"仓库以外":    {s.Dir, nil, []string{filepath.Join(s.Root, "x")}, true, nil, nil},
		"没写成":     {s.Dir, nil, []string{filepath.Join(main, "f")}, false, nil, nil},
		"本来就在主检出": {main, nil, []string{"f"}, true, nil, nil},
		"命令写的":    {s.Dir, nil, nil, true, nil, nil},
	} {
		t.Run(name, func(t *testing.T) {
			e := fields{"dir": c.dir, "actor": c.actor, "data": fields{"call": "x", "kind": []string{"write"}, "reads": []fields{}, "command": nil, "writes": c.writes, "ok": c.ok}}
			if c.writes == nil {
				e["data"].(fields)["writes"] = nil
				e["data"].(fields)["command"] = "echo x > " + filepath.Join(main, "f")
			}
			said := s.seat(e, false)
			if len(c.want) == 0 {
				if len(said) != 0 {
					t.Fatalf("多说了 %+v", said)
				}
				return
			}
			if len(said) != 1 || said[0].To != s.session || said[0].Wake || said[0].Need != "act" || said[0].ID != "notice/main-checkout/"+e["id"].(string) {
				t.Fatalf("%+v", said)
			}
			if (said[0].Actor == nil) != (c.to == nil) {
				t.Errorf("收件的子 agent 不对 %+v", said[0])
			}
			for _, part := range c.want {
				if !strings.Contains(said[0].Text, part) {
					t.Errorf("%q 里没有 %q", said[0].Text, part)
				}
			}
		})
	}
	// 子 agent 已经结束的，交给会话。
	said := s.seat(fields{"dir": s.Dir, "actor": child, "data": fields{"call": "x", "kind": []string{"write"}, "reads": []fields{}, "command": nil, "writes": []string{filepath.Join(main, "f")}, "ok": true}}, true)
	if len(said) != 1 || said[0].Actor != nil {
		t.Errorf("%+v", said)
	}
}
