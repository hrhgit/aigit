package main

import (
	"fmt"
	"maps"
	"os"
	"path/filepath"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 操作的字段顺序参与请求号计算，逐种写出可为空的值，和 serde 的枚举格式对齐。
type operation struct {
	Op          string       `json:"op"`
	Plan        *plan        `json:"plan,omitzero"`
	Result      *string      `json:"result,omitzero"`
	Lesson      []string     `json:"lesson,omitempty" kit:"optional"`
	Left        []string     `json:"left,omitempty" kit:"optional"`
	Blocked     *string      `json:"blocked,omitzero"`
	Say         *string      `json:"say,omitzero"`
	Settings    *settings    `json:"settings,omitzero"`
	On          *string      `json:"on,omitzero"`
	Destination *destination `json:"destination,omitzero"`
	ReplacedBy  *string      `json:"replaced_by,omitzero"`
	Full        bool         `json:"full,omitzero" kit:"optional"`
	Log         bool         `json:"log,omitzero" kit:"optional"`
	Recent      *int         `json:"recent,omitzero"`
}

func (o operation) MarshalJSON() ([]byte, error) {
	type raw operation
	switch o.Op {
	case "done":
		return encode(struct {
			Op     string   `json:"op"`
			Result *string  `json:"result"`
			Lesson []string `json:"lesson"`
			Left   []string `json:"left,omitempty"`
		}{o.Op, o.Result, o.Lesson, o.Left}), nil
	case "read":
		return encode(struct {
			Op     string `json:"op"`
			Full   bool   `json:"full"`
			Log    bool   `json:"log"`
			Recent *int   `json:"recent"`
		}{o.Op, o.Full, o.Log, o.Recent}), nil
	case "drop":
		return encode(struct {
			Op         string  `json:"op"`
			Result     *string `json:"result"`
			ReplacedBy *string `json:"replaced_by,omitzero"`
		}{o.Op, o.Result, o.ReplacedBy}), nil
	case "stop":
		return encode(struct {
			Op      string  `json:"op"`
			Blocked *string `json:"blocked"`
		}{o.Op, o.Blocked}), nil
	case "resume", "resume_configured":
		return encode(struct {
			Op       string    `json:"op"`
			Say      *string   `json:"say"`
			Settings *settings `json:"settings,omitzero"`
		}{o.Op, o.Say, o.Settings}), nil
	default:
		return encode(raw(o)), nil
	}
}

func (o *operation) UnmarshalJSON(data []byte) error {
	type raw operation
	if err := kit.Decode(data, (*raw)(o)); err != nil {
		return err
	}
	var valid bool
	switch o.Op {
	case "edit":
		valid = o.Plan != nil
	case "done":
		valid = o.Result != nil && o.Lesson != nil
	case "read":
		var args struct {
			Full bool `json:"full"`
			Log  bool `json:"log"`
		}
		return kit.Decode(data, &args)
	case "move":
		valid = o.On != nil
	case "resume_configured":
		valid = o.Settings != nil
	case "stop", "resume", "drop":
		valid = true
	}
	if !valid {
		return kit.Errorf("format", "未知或不完整的任务卡操作 %q", o.Op)
	}
	return nil
}

func (o operation) seen(c *card) *string {
	if o.Op == "edit" || o.Op == "done" || o.Op == "drop" || o.Op == "move" && o.Destination != nil {
		return ptr(fmt.Sprintf("%s:%d", c.dispatchRevision(), c.Revision))
	}
	return nil
}

type request struct {
	Machine    string    `json:"machine"`
	Card       string    `json:"card"`
	Generation uint64    `json:"generation"`
	Order      int64     `json:"order"`
	Operation  operation `json:"operation"`
	Seen       *string   `json:"seen,omitzero"`
}

type settled struct {
	Request  request `json:"request"`
	Response object  `json:"response"`
}

type mail struct {
	Requests map[string]request `json:"requests" kit:"optional"`
	Answers  map[string]object  `json:"answers" kit:"optional"`
}

type outbox struct {
	mail
	Settled map[string]settled `json:"settled,omitempty" kit:"optional"`
	// 与本机回答一起保存，远端快照只带 mail。
	RecentVersions map[string]recentVersion `json:"recent_versions,omitempty" kit:"optional"`
}

func (r repository) outbox() (outbox, error) {
	var box outbox
	err := readJSON(filepath.Join(r.root, "relay"), &box)
	if os.IsNotExist(err) {
		err = nil
	}
	if box.Requests == nil {
		box.Requests = map[string]request{}
	}
	if box.Answers == nil {
		box.Answers = map[string]object{}
	}
	if box.Settled == nil {
		box.Settled = map[string]settled{}
	}
	return box, err
}

func (b *outbox) save(root string) error {
	return kit.WriteFileAtomic(filepath.Join(root, "relay"), encode(b), false)
}

func (b *outbox) queue(w *card, machine string, op operation) (string, bool) {
	req := request{machine, w.ID, w.Generation, w.ordered(), op, op.seen(w)}
	key := digest(encode(req))
	if _, ok := b.Requests[key]; ok {
		return key, false
	}
	if op.Op == "read" {
		maps.DeleteFunc(b.Requests, func(_ string, q request) bool { return q.Card == w.ID && q.Operation.Op == "read" })
	} else {
		delete(b.Settled, key)
	}
	b.Requests[key] = req
	return key, true
}

func (cs *cards) answer(machine, key string) object {
	if a := cs.mail[machine].Answers[key]; a != nil {
		return a
	}
	return cs.outgoing.Answers[key]
}

func (cs *cards) observeOperations(c *card, row object) bool {
	ops := object{}
	pending := false
	for key, s := range cs.outgoing.Settled {
		if s.Request.Card == c.ID {
			ops[key] = object{"request": s.Request, "pending": false, "response": s.Response}
		}
	}
	for key, req := range cs.outgoing.Requests {
		if req.Card == c.ID && req.Operation.Op != "read" {
			reply := cs.answer(req.Machine, key)
			pending = pending || reply == nil
			ops[key] = object{"request": req, "pending": reply == nil, "response": nullable(reply)}
		}
	}
	if len(ops) > 0 {
		row["operations"] = ops
	}
	return pending
}

func nullable(o object) any {
	if o == nil {
		return nil
	}
	return o
}

func (cs *cards) acknowledge() bool {
	changed := false
	b := &cs.outgoing
	for key, req := range b.Requests {
		if req.Operation.Op == "read" {
			continue
		}
		if reply := cs.answer(req.Machine, key); reply != nil {
			b.Settled[key] = settled{req, reply}
			delete(b.Requests, key)
			changed = true
		}
	}
	return changed
}
