package main

import (
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type turns struct {
	Turns []kit.AgentTurn `json:"turns"`
}

type mail struct {
	From   string  `json:"from"`
	Key    *string `json:"key" kit:"nullable"`
	State  string  `json:"state"`
	Origin struct {
		Dir string `json:"dir"`
	} `json:"origin"`
}
type inbox struct {
	Messages []mail `json:"messages"`
}
type card struct {
	State string `json:"state"`
	Goal  string `json:"goal" kit:"optional"`
	Dir   string `json:"dir" kit:"optional"`
	To    string `json:"to" kit:"optional"`
	Agent string `json:"agent" kit:"optional"`
	Start int64  `json:"start" kit:"optional"`
}

// true 只表示已经确认可以续会话或另派。可能送到的待办仍归原作者。
func (s *service) author(j *job, it item) (bool, error) {
	t := j.Target
	if j.TellDir != nil && (*j.TellDir != t.Dir || it.Key != j.SentKey) {
		if err := j.clear(); err != nil {
			return false, kit.Errorf(noticeError(err), "%v", err)
		}
	}
	same := j.TellDir != nil && j.SentText == it.Text && slices.Equal(j.SentPaths, it.Paths)
	if same && j.Confirmed == it.Anchor && !j.Checking {
		j.State = "told"
		return false, nil
	}
	_, _, exact := strings.Cut(t.Agent, "/")
	if it.Need != "fix" || !exact {
		if it.Need == "fix" && it.Recheck && s.dispatch {
			return true, nil
		}
		return false, s.tell(j, it, t.Dir, "", "", same)
	}
	sessions, err := kit.AgentSessions(t.Dir)
	if err != nil {
		return false, kit.Errorf(noticeError(err), "%v", err)
	}
	active := false
	for _, v := range sessions {
		if v.Session == t.Agent && v.Dir == t.Dir {
			if v.Phase != "idle" {
				return false, nil
			}
			active = true
			break
		}
	}
	var pending inbox
	if err := kit.Aigit(t.Dir, &pending, "agent", "messages", "--to", t.Agent, "--json"); err != nil {
		return false, kit.Errorf(noticeError(err), "%v", err)
	}
	for _, m := range pending.Messages {
		if m.From == "fix" && m.Key != nil && *m.Key == it.Key && m.Origin.Dir == t.Dir {
			if !active || m.State != "waiting" || same {
				j.State = "told"
				j.Pending = true
				return false, nil
			}
		}
	}
	if !active {
		return true, j.clear()
	}
	return false, s.tell(j, it, t.Dir, t.Agent, "", same)
}

func (s *service) tell(j *job, it item, dir, session, next string, same bool) error {
	if !s.current() {
		return nil
	}
	if same && !j.Checking && j.Pending {
		j.Confirmed = it.Anchor
		j.State = "told"
		return nil
	}
	var actor string
	if session == "" {
		writers, err := kit.ReadWriters(dir, kit.Aigit)
		if err == nil {
			session, actor, err = writers.Responsible(it.Paths)
		}
		if err != nil {
			return kit.Errorf(noticeError(err), "%v", err)
		}
	}
	args := kit.WriterArgs("fix", it.Key, session, actor, it.Text, it.Paths, it.Need != "know")
	if next != "" {
		args = kit.SayArgs("fix", it.Key, session, it.Text, nil, true)
		args[len(args)-1] = `["next","turn.end","idle"]`
	}
	var answer inbox
	if err := invoke(dir, nil, &answer, append(args, "--check")...); err != nil {
		return kit.Errorf(noticeError(err), "%v", err)
	}
	if len(answer.Messages) != 1 {
		return kit.Errorf("tell_failed", "没有收到送话回执")
	}
	j.TellDir = &dir
	j.SentKey = it.Key
	j.SentText = it.Text
	j.SentPaths = it.Paths
	j.Confirmed = it.Anchor
	j.Pending = answer.Messages[0].State != "delivered"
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
			if v.Dir == c.Dir && strings.HasPrefix(v.Session, c.To+"/") && v.Start >= c.Start {
				host, session, _ = strings.Cut(v.Session, "/")
			}
		}
	}
	if session == "" {
		return nil
	}
	it.Paths = nil
	return s.tell(j, it, c.Dir, host+"/"+session, host, false)
}
