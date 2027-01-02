package main

import (
	"bytes"
	"encoding/json/jsontext"
	"fmt"
	"os/exec"
	"path/filepath"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type snapshot struct {
	DirID      string         `json:"dir_id"`
	Head       string         `json:"head"`
	Main       string         `json:"main"`
	Carried    *string        `json:"carried_version" kit:"nullable"`
	Published  *string        `json:"published" kit:"nullable"`
	Missed     jsontext.Value `json:"missed_landing" kit:"nullable"`
	Pending    []string       `json:"pending"`
	Unresolved []string       `json:"unresolved"`
	Unfinished bool           `json:"unfinished_write"`
	Status     *status        `json:"status" kit:"nullable"`
}

type version struct {
	Commit string `json:"commit"`
	Base   string `json:"base"`
	Who    struct {
		Agent *string `json:"agent"`
	} `json:"who"`
}
type status struct {
	Change struct {
		ID    string `json:"id"`
		State string `json:"state"`
	} `json:"change"`
	Version *version `json:"version" kit:"nullable"`
	Queue   *entry   `json:"queue" kit:"nullable"`
	Last    *struct {
		Version string `json:"version"`
	} `json:"last_landed" kit:"nullable"`
}

type observed struct {
	Number  *int64 `json:"entry" kit:"nullable"`
	Version string `json:"version"`
	State   string `json:"state"`
}

type entry struct {
	observed
	Change string  `json:"change"`
	Reason string  `json:"reason"`
	Main   *string `json:"main"`
	Detail *struct {
		Paths   []string `json:"paths" kit:"optional"`
		Main    *string  `json:"main"`
		By      string   `json:"by" kit:"optional"`
		Message string   `json:"message" kit:"optional"`
		Code    string   `json:"code" kit:"optional"`
		Infra   bool     `json:"infra" kit:"optional"`
	} `json:"detail"`
}

func (s snapshot) version() string {
	if s.Status == nil || s.Status.Change.State != "open" || s.Status.Version == nil {
		return ""
	}
	return s.Status.Version.Commit
}

func value(s *string) string {
	if s == nil {
		return ""
	}
	return *s
}

func publish(dir, session string, paths, release []string, follow bool) (snapshot, error) {
	args := []string{"publish", "--json", "--agent-on-change"}
	for _, p := range paths {
		args = append(args, "--path", p)
	}
	args = kit.ReleaseOnPublish(args, release, follow)
	cmd := kit.Command(dir, "", args...)
	cmd.Env = append(cmd.Env, "AIGIT_AGENT="+session)
	var s snapshot
	data, err := cmd.Output()
	if err != nil {
		return s, commandError(cmd, err, data)
	}
	if err := kit.Decode(data, &s); err != nil {
		return s, err
	}
	if v := s.version(); v != "" && v != value(s.Carried) {
		return s, kit.Errorf("behind", "这个目录还没接上别人代发的版本 %s", v)
	}
	return s, nil
}

func commandError(cmd *exec.Cmd, err error, data []byte) error {
	if len(data) > 0 {
		if problem := kit.Checked(data, &struct{}{}, cmd.String()); problem != nil {
			return problem
		}
	}
	if exit, ok := err.(*exec.ExitError); ok {
		return kit.Errorf("aigit", "%s：%v %s", cmd.String(), err, exit.Stderr)
	}
	return err
}

func occupied(dir string) (bool, error) {
	holds, err := kit.Holds(dir)
	if err != nil {
		return false, err
	}
	for _, h := range holds {
		if h.Until != nil && !managedHold(h.Key) {
			return true, nil
		}
	}
	return false, nil
}

func managedHold(key string) bool {
	for _, prefix := range []string{kit.RunHoldPrefix, "aigit-agent-bg-", "aigit-agent-tool-"} {
		if kit.HashedHoldKey(key, prefix) {
			return true
		}
	}
	return false
}

// 用分支上自己的提交说明。自动跟上主干产生的合并提交和主干上的提交都不能算。
func subject(dir string, s snapshot, exclude string) (string, error) {
	if s.Head == s.Main || s.Head == s.Status.Version.Base || s.Head == exclude {
		return "", nil
	}
	args := []string{"log", "--no-merges", "--format=%s", s.Head, "--not", s.Main, s.Status.Version.Base}
	if exclude != "" {
		args = append(args, exclude)
	}
	out, err := kit.Command(dir, "git", args...).Output()
	title, others, multiple := strings.Cut(strings.TrimSpace(string(out)), "\n")
	if multiple {
		title += "\n\n" + others
	}
	return title, err
}

func enqueue(dir string, s snapshot) (*entry, error) {
	title, err := subject(dir, s, "")
	if err != nil {
		return nil, err
	}
	var previous *observed
	if q := s.Status.Queue; q != nil {
		previous = &q.observed
	}
	req := map[string]any{"op": "enqueue", "change": s.Status.Change.ID, "version": s.version(), "expect": map[string]any{"queue": previous}, "message": title}
	if title == "" {
		req["message"] = filepath.Base(dir)
		req["files"] = 3
	}
	var q entry
	if err := kit.Request(dir, req, &q); err != nil {
		return nil, err
	}
	if q.Change != s.Status.Change.ID || q.Version != s.version() {
		return nil, kit.Errorf("changed", "收到其他版本的落地结果")
	}
	return &q, nil
}

// waitSeconds 是收尾时最多等结果多久。底座等插件回答最多 5 秒，
// 没等到的由内核事件或定时接着核对。
const waitSeconds = "3"

func finish(dir string, q *entry) (*entry, error) {
	if q.Number == nil {
		return nil, kit.Errorf("queue", "排队回答缺少条目号")
	}
	cmd := kit.Command(dir, "", "queue", "wait", fmt.Sprint(*q.Number), "--timeout", waitSeconds, "--json")
	data, err := cmd.Output()
	// 落了或还在排时条目在最外层，被拒和取消时在错误的 data 里。
	var result struct {
		Entry *entry `json:"entry"`
		Data  *struct {
			Entry *entry `json:"entry"`
		} `json:"data"`
	}
	problem := kit.Decode(bytes.TrimSpace(data), &result)
	got := result.Entry
	if got == nil && result.Data != nil {
		got = result.Data.Entry
	}
	switch {
	case got == nil && err != nil:
		return nil, commandError(cmd, err, data)
	case problem != nil:
		return nil, problem
	case got == nil:
		return nil, kit.Errorf("queue", "排队回答缺少条目")
	}
	if got.Number == nil || *got.Number != *q.Number || got.Change != q.Change || got.Version != q.Version {
		return nil, kit.Errorf("changed", "等待时队列已换版")
	}
	return got, nil
}
