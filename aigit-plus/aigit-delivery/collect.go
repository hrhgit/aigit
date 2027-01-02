package main

import (
	"encoding/json/jsontext"
	"errors"
	"os"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	contextEntries = 10
	collecting     = "collecting"
	complete       = "complete"
	short          = "short"
	unavailable    = "unavailable"
)

type deliveryEvent struct {
	kit.PeerEvent
	At   int64   `json:"at"`
	Turn *string `json:"turn" kit:"nullable"`
}

type output struct {
	At   int64  `json:"at"`
	Text string `json:"text"`
}

type outputPage struct {
	Before   []output       `json:"before"`
	After    []output       `json:"after"`
	AnchorAt *int64         `json:"anchor_at" kit:"nullable"`
	Cursor   jsontext.Value `json:"cursor" kit:"nullable"`
	Ended    bool           `json:"ended"`
}

type messageBody struct {
	ID    string           `json:"id"`
	Text  string           `json:"text"`
	At    int64            `json:"at"`
	When  []jsontext.Value `json:"when"`
	Cause *string          `json:"cause" kit:"nullable"`
}

type historyProblem struct {
	Code    string `json:"code"`
	Message string `json:"message"`
}

type summary struct {
	ID          string `json:"id"`
	Session     string `json:"session"`
	At          int64  `json:"at"`
	From        string `json:"from"`
	Via         string `json:"via"`
	Status      string `json:"status"`
	BeforeCount int    `json:"before_count"`
	AfterCount  int    `json:"after_count"`
}

type record struct {
	summary
	Event    uint64          `json:"event"`
	Attempt  string          `json:"attempt"`
	Offered  int64           `json:"offered_at"`
	Dir      string          `json:"dir"`
	Actor    *string         `json:"actor" kit:"nullable"`
	Turn     *string         `json:"turn" kit:"nullable"`
	Need     string          `json:"need,omitzero" kit:"optional"`
	Key      *string         `json:"key" kit:"nullable"`
	Hook     string          `json:"hook,omitzero" kit:"optional"`
	Triggers []uint64        `json:"triggers,omitzero" kit:"optional"`
	Message  *messageBody    `json:"message" kit:"nullable"`
	AnchorAt *int64          `json:"anchor_at" kit:"nullable"`
	Before   []output        `json:"before"`
	After    []output        `json:"after"`
	Problem  *historyProblem `json:"problem" kit:"nullable"`
	Cursor   jsontext.Value  `json:"-"`
}

func (e *deliveryEvent) delivery() (*record, error) {
	r := &record{
		summary: summary{ID: e.ID, Session: e.Session, At: e.At, Status: collecting},
		Event:   e.Seq, Dir: e.Dir, Actor: e.Actor, Turn: e.Turn, Before: []output{}, After: []output{},
	}
	switch e.Type {
	case "message.delivered":
		var data struct {
			ID        string  `json:"message"`
			From      string  `json:"from"`
			Need      string  `json:"need"`
			Key       *string `json:"key" kit:"nullable"`
			Via       *string `json:"via" kit:"nullable"`
			Attempt   string  `json:"attempt" kit:"optional"`
			Offered   int64   `json:"offered_at" kit:"optional"`
			Recipient string  `json:"recipient_repo" kit:"optional"`
		}
		if err := kit.Decode(e.Data, &data); err != nil {
			return nil, err
		}
		if data.From == "cli" || data.Recipient != e.Repo || data.Via == nil || data.Attempt == "" || data.Offered <= 0 {
			return nil, nil
		}
		r.ID, r.From, r.Via, r.Need, r.Key = data.ID, data.From, *data.Via, data.Need, data.Key
		r.Attempt, r.Offered = data.Attempt, data.Offered
	case "hook.replied":
		var data struct {
			Hook     string   `json:"hook"`
			Via      string   `json:"via"`
			Offered  int64    `json:"offered_at"`
			Triggers []uint64 `json:"triggers"`
		}
		if err := kit.Decode(e.Data, &data); err != nil {
			return nil, err
		}
		r.From, r.Via, r.Hook, r.Triggers = "hook", data.Via, data.Hook, data.Triggers
		r.Attempt, r.Offered = strings.TrimSuffix(e.ID, ".replied"), data.Offered
	default:
		return nil, nil
	}
	return r, nil
}

type collector struct{ db *archive }

func (c *collector) close() {
	if c.db != nil {
		_ = c.db.Close()
	}
}

func (c *collector) receive(p *kit.Peer, e *deliveryEvent) (any, error) {
	r, err := e.delivery()
	if err != nil {
		return nil, err
	}
	finish := e.Type == "session.end"
	if r == nil && !finish && e.Type != "turn.end" && e.Type != "session.idle" {
		return nil, nil
	}
	if c.db == nil {
		mode := "rw"
		if r != nil {
			mode = "rwc"
		}
		c.db, err = openArchive(e.Repo, mode)
		if errors.Is(err, os.ErrNotExist) {
			return nil, nil
		}
		if err != nil {
			return nil, err
		}
	}
	if r != nil {
		return nil, c.begin(p, r)
	}
	return nil, c.advance(p, e, finish)
}

func (c *collector) begin(p *kit.Peer, r *record) error {
	old, err := c.db.find(r.ID)
	if err != nil || old != nil {
		return err
	}
	if r.Hook == "" {
		var got struct {
			Messages []messageBody `json:"messages"`
		}
		err = p.Call("messages", r.Dir, map[string]any{"ids": []string{r.ID}}, &got)
		if err == nil && len(got.Messages) == 1 {
			r.Message = &got.Messages[0]
		}
	}
	r.read(p, r.Dir, false)
	return c.db.save(r)
}

func (c *collector) advance(p *kit.Peer, e *deliveryEvent, finish bool) error {
	rows, err := c.db.pending(e.Session)
	if err != nil {
		return err
	}
	for _, r := range rows {
		if r.read(p, e.Dir, finish) {
			err = errors.Join(err, c.db.save(r))
		}
	}
	return err
}

func (r *record) read(p *kit.Peer, dir string, finish bool) bool {
	args := map[string]any{"session": r.Session, "actor": r.Actor, "at": r.Offered, "count": contextEntries}
	if r.Via == "wake" || r.Via == "interrupt" {
		args["mark"] = "[" + r.From + " · " + r.ID + "]"
	}
	if len(r.Cursor) > 0 {
		args["cursor"] = r.Cursor
	}
	var got outputPage
	if err := p.Call("output-window", dir, args, &got); err != nil {
		problem := kit.AsError(err)
		changed := r.Problem == nil || r.Problem.Code != problem.Code
		r.Problem = &historyProblem{Code: problem.Code, Message: problem.Message}
		if finish || problem.Code == "unsupported" || problem.Code == "history_changed" {
			r.Status, r.Cursor = unavailable, nil
			return true
		}
		return changed
	}
	changed := string(r.Cursor) != string(got.Cursor) || r.Problem != nil
	if r.AnchorAt == nil && got.AnchorAt != nil {
		r.AnchorAt, r.Before = got.AnchorAt, got.Before
		changed = true
	}
	r.After = append(r.After, got.After...)
	r.BeforeCount, r.AfterCount = len(r.Before), len(r.After)
	r.Cursor, r.Problem = got.Cursor, nil
	switch {
	case len(r.After) == contextEntries:
		r.Status, r.Cursor = complete, nil
		return true
	case finish || got.Ended:
		r.Status, r.Cursor = short, nil
		return true
	}
	return changed || len(got.After) > 0
}
