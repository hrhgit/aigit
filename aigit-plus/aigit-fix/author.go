package main

import (
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type turn struct {
	Dir     string `json:"dir"`
	Agent   string `json:"agent"`
	Session string `json:"session"`
	State   string `json:"state" kit:"optional"`
	Start   int64  `json:"start" kit:"optional"`
}

type turns struct {
	Turns []turn `json:"turns" kit:"optional"`
}

type held struct {
	Key    string `json:"key"`
	Sent   bool   `json:"sent" kit:"optional"`
	Wake   bool   `json:"wake_unconfirmed" kit:"optional"`
	Reason string `json:"reason" kit:"optional"`
	Main   string `json:"main" kit:"optional"`
}

type wake struct {
	OK bool  `json:"ok"`
	At int64 `json:"at"`
}

type sessionInfo struct {
	Dir     string `json:"dir"`
	Agent   string `json:"agent" kit:"optional"`
	Session string `json:"session" kit:"optional"`
	Idle    *int64 `json:"idle"`
	Ended   *int64 `json:"session_ended"`
	Held    []held `json:"held" kit:"optional"`
	Woken   *wake  `json:"woken"`
}

type summary struct {
	Dirs []sessionInfo `json:"dirs" kit:"optional"`
	Held []held        `json:"held" kit:"optional"`
}

type card struct {
	State string `json:"state"`
	Goal  string `json:"goal" kit:"optional"`
	Dir   string `json:"dir" kit:"optional"`
	To    string `json:"to" kit:"optional"`
	Agent string `json:"agent" kit:"optional"`
	Start int64  `json:"start" kit:"optional"`
}

func (a summary) find(dir, host, session string) *sessionInfo {
	for _, v := range a.Dirs {
		if v.Dir == dir && v.Agent == host && v.Session == session {
			return &v
		}
	}
	return nil
}

func note(list []held, key string) *held {
	for _, v := range list {
		if v.Key == key {
			return &v
		}
	}
	return nil
}

// true 只表示已经确认可以续会话或另派。可能送到的待办仍归原作者。
func (s *service) author(j *job, it item) (bool, error) {
	t := j.Target
	if j.TellDir != nil && (*j.TellDir != t.Dir || it.Key != j.SentKey) {
		if err := j.clear(); err != nil {
			return false, err
		}
	}
	same := j.TellDir != nil && j.SentText == it.Text && slices.Equal(j.SentPaths, it.Paths)
	if same && j.Confirmed == it.Anchor && !j.Checking {
		j.State = "told"
		return false, nil
	}
	host, session, exact := strings.Cut(t.Agent, "/")
	if it.Need != "fix" || !exact {
		if it.Need == "fix" && it.Recheck && s.dispatch {
			return true, nil
		}
		return false, s.tell(j, it, t.Dir, "", "", same)
	}
	var status summary
	if err := kit.Aigit(t.Dir, &status, "agent", "status", "--summary", "--json"); err != nil {
		return false, err
	}
	current := status.find(t.Dir, host, session)
	var history turns
	if err := kit.Aigit(t.Dir, &history, "agent", "turns", "--agent", t.Agent, "--dir", t.Dir, "--last", "1", "--json"); err != nil {
		return false, err
	}
	var state string
	for _, v := range history.Turns {
		if v.Agent == host && v.Session == session && v.Dir == t.Dir {
			state = v.State
		}
	}
	if (state == "running" || state == "waiting") && (current == nil || current.Ended == nil) {
		return false, nil
	}
	if current == nil || current.Ended != nil {
		if j.Pending || note(status.Held, it.Key) != nil {
			j.State = "told"
			return false, nil
		}
		return true, j.clear()
	}
	if current.Idle == nil && state != "done" && state != "failed" {
		return false, nil
	}
	if n := note(current.Held, it.Key); n != nil && (n.Sent || n.Wake) {
		j.State = "told"
		j.Pending = true
		return false, nil
	}
	if !s.dispatch && j.Handoff == nil {
		return false, s.tell(j, it, t.Dir, "", "", same)
	}
	before := now()
	if err := s.tell(j, it, t.Dir, session, "", same); err != nil || !j.Pending {
		return false, err
	}
	var after summary
	if err := kit.Aigit(t.Dir, &after, "agent", "status", "--summary", "--json"); err != nil {
		return false, err
	}
	c := after.find(t.Dir, host, session)
	if c != nil && c.Idle != nil && c.Woken != nil && !c.Woken.OK && c.Woken.At >= before {
		if n := note(c.Held, it.Key); n != nil && n.Main == it.Anchor && n.Reason == "waiting" && !n.Sent && !n.Wake {
			return true, j.clear()
		}
	}
	return false, nil
}

func (s *service) tell(j *job, it item, dir, session, next string, same bool) error {
	if !s.current() {
		return nil
	}
	args := []string{"agent", "tell", "--key", it.Key}
	var answer struct {
		Confirmed bool `json:"confirmed" kit:"optional"`
		Waiting   bool `json:"waiting" kit:"optional"`
	}
	if same && it.Anchor != "" && kit.Aigit(dir, &answer, append(args, "--main", it.Anchor, "--json")...) == nil && answer.Confirmed {
		j.Confirmed = it.Anchor
		j.State = "told"
		j.Checking = false
		return nil
	}
	if session == "" {
		args = append(args, "--to-responsible")
	} else {
		args = append(args, "--to", session)
	}
	if next != "" {
		args = append(args, "--next-tool", next)
	}
	if it.Need != "know" {
		args = append(args, "--todo")
	}
	var data []byte
	if len(it.Paths) > 0 {
		args = append(args, "--paths-from", "-")
		data = []byte(strings.Join(it.Paths, "\n") + "\n")
	}
	args = append(args, "--text", it.Text)
	if it.Anchor != "" {
		args = append(args, "--main", it.Anchor)
	}
	if err := invoke(dir, data, &answer, args...); err != nil {
		if kit.AsError(err).Code == "plugin_not_found" {
			return err
		}
		return kit.Errorf("tell_failed", "发送失败：%v", err)
	}
	j.TellDir = &dir
	j.SentKey = it.Key
	j.SentText = it.Text
	j.SentPaths = it.Paths
	j.Confirmed = it.Anchor
	j.Pending = answer.Waiting
	j.Checking = false
	j.State = "told"
	if j.Handed == 0 && it.Need == "fix" {
		j.Handed = now()
	}
	return nil
}

func (s *service) readCard(id string) (card, error) {
	var answer struct {
		Card card `json:"card"`
	}
	err := kit.Aigit(s.git.CommonDir, &answer, "card", "show", id, "--json")
	return answer.Card, err
}

func (s *service) updateCard(j *job, it item) error {
	if j.SentText == it.Text {
		return nil
	}
	c, err := s.readCard(*j.Card)
	if err != nil {
		return err
	}
	if !slices.Contains([]string{"active", "waiting", "paused"}, c.State) {
		return nil
	}
	if c.Goal != it.Text && s.current() {
		if err = kit.Aigit(s.git.CommonDir, &struct{}{}, "card", "edit", *j.Card, "--goal", it.Text, "--json"); err != nil {
			return err
		}
	}
	if c.State != "active" || c.Dir == "" {
		return nil
	}
	host, session, ok := strings.Cut(c.Agent, "/")
	if !ok {
		var history turns
		if err = kit.Aigit(s.git.CommonDir, &history, "agent", "turns", "--dir", c.Dir, "--since", strconv.FormatInt(c.Start, 10), "--json"); err != nil {
			return err
		}
		for _, v := range history.Turns {
			if v.Dir == c.Dir && v.Agent == c.To && v.Start >= c.Start {
				host, session = v.Agent, v.Session
			}
		}
	}
	if session == "" {
		return nil
	}
	it.Paths = nil
	return s.tell(j, it, c.Dir, session, host, false)
}
