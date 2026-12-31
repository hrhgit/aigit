package main

import (
	"bytes"
	"encoding/json/jsontext"
	"fmt"
	"io"
	"os"
	"strconv"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type turn struct {
	Dir     string  `json:"dir"`
	Agent   string  `json:"agent"`
	Session string  `json:"session"`
	Start   *int64  `json:"start"`
	Reply   *string `json:"reply"`
	raw     jsontext.Value
}

func (w *worker) session() (string, error) {
	c, err := w.show(w.id)
	if err != nil {
		return "", err
	}
	if c.Agent != nil {
		_, session, _ := strings.Cut(*c.Agent, "/")
		return session, nil
	}
	last, err := w.latest(c.Dir, value(c.To), c.Start, "")
	if err != nil || last == nil {
		return "", err
	}
	return last.Session, nil
}

func (w *worker) latest(dir, to string, since int64, session string) (*turn, error) {
	args := []string{"agent", "turns", "--since", strconv.FormatInt(since, 10), "--dir", dir}
	if session != "" {
		args = append(args, "--agent", to+"/"+session, "--last", "1")
	}
	var result struct {
		Turns []jsontext.Value `json:"turns"`
	}
	if err := command(w.cwd, &result, args...); err != nil {
		return nil, err
	}
	for i := len(result.Turns) - 1; i >= 0; i-- {
		var t turn
		raw := result.Turns[i]
		// --since 也会返回此前开始、本轮才结束的请求。无开始时间的记录无法归入本轮。
		if err := kit.Decode(raw, &t); err != nil {
			return nil, err
		}
		if t.Start == nil || *t.Start < since {
			continue
		}
		if t.Dir == dir && t.Agent == to && (session == "" || t.Session == session) {
			if err := raw.Canonicalize(); err != nil {
				return nil, err
			}
			t.raw = raw
			return &t, nil
		}
	}
	return nil, nil
}

type outcome struct {
	status  *os.ProcessState
	current *card
	turn    *turn
	offset  int64
}

func (w *worker) execute(a *assignment, session, why string, r *repair) (*outcome, error) {
	started := time.Now().Unix()
	previous, err := w.latest(a.Dir, a.To, started, session)
	if err != nil {
		return nil, err
	}
	log, err := w.openLog(w.id)
	if err != nil {
		return nil, err
	}
	defer func() { _ = log.Close() }()
	suffix := ""
	if session != "" {
		suffix = "，续做会话 " + session
	}
	if _, err := fmt.Fprintf(log, "任务卡 %s 开始执行 %s，换机代次 %d%s\n", w.id, a.Execution, a.Generation, suffix); err != nil {
		return nil, err
	}
	info, err := log.Stat()
	if err != nil {
		return nil, err
	}
	status, err := w.launch(a, session, why, r, log)
	if err != nil {
		return nil, err
	}
	c, err := w.show(w.id)
	if err != nil {
		return nil, err
	}
	if c.Revision != a.Revision {
		return nil, kit.Errorf("rescheduled", "任务卡已经重新安排")
	}
	current, err := w.latest(c.Dir, value(c.To), started, session)
	if err != nil {
		return nil, err
	}
	if previous != nil && current != nil && bytes.Equal(previous.raw, current.raw) {
		current = nil
	}
	if c.Launch != nil && c.Launch.Error != nil {
		return nil, c.launchError(*c.Launch.Error)
	}
	return &outcome{status, c, current, info.Size()}, nil
}

func (o *outcome) lastSaid(path string) string {
	var text string
	if o.turn != nil {
		text = strings.TrimSpace(value(o.turn.Reply))
	}
	if text == "" {
		if file, err := os.Open(path); err == nil {
			defer func() { _ = file.Close() }()
			if _, err := file.Seek(o.offset, io.SeekStart); err == nil {
				data, _ := io.ReadAll(file)
				text = strings.TrimSpace(strings.ToValidUTF8(string(data), "�"))
			}
		}
	}
	if text == "" {
		return "没有输出"
	}
	return strings.TrimSpace(text[strings.LastIndexByte(text, '\n')+1:])
}
