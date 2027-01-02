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
	Agent   string  `json:"-"`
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
	turns, err := w.turns(c.Dir, value(c.To), c.Start, "")
	if err != nil || len(turns) == 0 {
		return "", err
	}
	return turns[len(turns)-1].Session, nil
}

// turns 按时间顺序给出这个目录里 since 以后开始的请求。
func (w *worker) turns(dir, to string, since int64, session string) ([]turn, error) {
	args := []string{"agent", "turns", "--since", strconv.FormatInt(since, 10), "--dir", dir}
	if session != "" {
		args = append(args, "--agent", to+"/"+session)
	}
	var result struct {
		Turns []jsontext.Value `json:"turns"`
	}
	if err := command(w.cwd, &result, args...); err != nil {
		return nil, err
	}
	var turns []turn
	for _, raw := range result.Turns {
		var t turn
		// --since 也会返回此前开始、本轮才结束的请求。无开始时间的记录无法归入本轮。
		if err := kit.Decode(raw, &t); err != nil {
			return nil, err
		}
		t.Agent, t.Session, _ = strings.Cut(t.Session, "/")
		if t.Start == nil || *t.Start < since {
			continue
		}
		if t.Dir == dir && t.Agent == to && (session == "" || t.Session == session) {
			if err := raw.Canonicalize(); err != nil {
				return nil, err
			}
			t.raw = raw
			turns = append(turns, t)
		}
	}
	return turns, nil
}

// newTurn 给出启动后多了记录或记录有变化的会话里最新的一条。请求记录只精确到秒，
// 同一会话相邻两轮可能逐字相同，所以内容之外还要比条数。
func newTurn(before, after []turn) *turn {
	type seen struct {
		count int
		last  jsontext.Value
	}
	index := func(turns []turn) map[string]seen {
		sessions := map[string]seen{}
		for _, t := range turns {
			sessions[t.Session] = seen{sessions[t.Session].count + 1, t.raw}
		}
		return sessions
	}
	old, now := index(before), index(after)
	for i := len(after) - 1; i >= 0; i-- {
		session := after[i].Session
		if now[session].count != old[session].count || !bytes.Equal(now[session].last, old[session].last) {
			return &after[i]
		}
	}
	return nil
}

type outcome struct {
	status  int
	current *card
	turn    *turn
	offset  int64
}

func (w *worker) execute(a *assignment, session, why string, r *guardReply) (*outcome, error) {
	started := time.Now().Unix()
	before, err := w.turns(a.Dir, a.To, started, session)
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
	after, err := w.turns(c.Dir, value(c.To), started, session)
	if err != nil {
		return nil, err
	}
	if c.Launch != nil && c.Launch.Error != nil {
		return nil, c.launchError(*c.Launch.Error)
	}
	return &outcome{status, c, newTurn(before, after), info.Size()}, nil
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
