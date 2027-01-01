package main

import (
	"fmt"
	"strings"
)

type message struct {
	ID   string   `json:"id"`
	To   string   `json:"to"`
	Text string   `json:"text"`
	Need string   `json:"need"`
	When []string `json:"when"`
}

func (q *entry) active() bool { return q.State == "queued" || q.State == "waiting" }

func (s snapshot) needsRequest() bool {
	v := s.version()
	if s.Status.Last != nil && s.Status.Last.Version == v {
		return false
	}
	q := s.Status.Queue
	if q == nil || q.Version != v {
		return true
	}
	main := value(q.Main)
	if main == "" && q.Detail != nil {
		main = value(q.Detail.Main)
	}
	return q.State == "noop" || q.State == "rejected" && (q.Reason == "conflict" || main != "" && main != s.Main)
}

func (w *work) land(s snapshot) (*message, error) {
	if s.Unfinished || len(s.Pending) > 0 || len(s.Unresolved) > 0 || s.Missed.Kind() != 'n' {
		return nil, nil
	}
	held, err := occupied(w.Dir)
	if err != nil || held {
		return nil, err
	}
	q := s.Status.Queue
	if s.needsRequest() {
		// 被杀后重复核对同一版，已有条目或已经落地时由中心给出结局。
		if err := w.save(); err != nil {
			return nil, err
		}
		q, err = enqueue(w.Dir, s)
		if err != nil {
			return nil, err
		}
	}
	ending := w.Ending
	w.Ending, w.Due, w.Commit = "", "", false
	if q == nil || q.Version != w.Version {
		return nil, nil
	}
	if q.active() && ending != "" {
		q, err = finish(w.Dir, q)
		if err != nil {
			return nil, err
		}
	}
	if q.State == "landed" || q.State == "noop" {
		clear(w.Failed)
		clear(w.Writers)
	}
	if q.State != "rejected" || q.Reason != "conflict" || ending == "" {
		return nil, nil
	}
	to := w.Author
	if to == "" {
		to = ending
	}
	files := ""
	if q.Detail != nil && len(q.Detail.Paths) > 0 {
		files = "（" + strings.Join(q.Detail.Paths, "、") + "）"
	}
	return &message{ID: fmt.Sprintf("autoland/%s/%s/%s", s.DirID, q.Change, q.Version), To: to, Need: "act", When: []string{"turn.end", "idle"},
		Text: "落地时和主干改到了同一处" + files + "。在 " + w.Dir + " 运行 aigit merge，解决冲突后运行 aigit sync。"}, nil
}
