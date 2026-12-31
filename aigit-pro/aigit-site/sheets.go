package main

import (
	"fmt"
	"maps"
	"slices"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
	maxkit "github.com/hrhgit/aigit/aigit-pro/aigit-max/aigit-max-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

type cachedSheet struct {
	manifest  *multi.Manifest
	forgotten bool
	report    webkit.Object
	cards     []webkit.Object
	errors    []string
}

type machinesView struct {
	active    []*multi.Manifest
	forgotten map[string]bool
	rows      []webkit.Object
	reported  []webkit.Object
	cards     []webkit.Object
	errors    []webkit.Object
}

type sheets struct {
	raw     multi.Sheets
	entries map[string]*cachedSheet
}

func newSheets() sheets {
	return sheets{entries: map[string]*cachedSheet{}}
}

func sheetError(id, message string) webkit.Object {
	return webkit.Object{"machine": id, "what": id, "message": message}
}

func sessionObjects(list []maxkit.AgentSession) []webkit.Object {
	out := make([]webkit.Object, 0, len(list))
	for _, s := range list {
		var idle any
		if s.IdleSince != nil {
			idle = *s.IdleSince
		}
		row := webkit.Object{
			"agent":      s.Agent,
			"session":    s.Session,
			"dir":        s.Dir,
			"idle_since": idle,
		}
		if s.Title != nil {
			row["title"] = *s.Title
		}
		out = append(out, row)
	}
	return out
}

func turnObjects(list []maxkit.SharedTurn) []webkit.Object {
	out := make([]webkit.Object, 0, len(list))
	for _, t := range list {
		var end any
		if t.End != nil {
			end = *t.End
		}
		row := webkit.Object{
			"agent":   t.Agent,
			"session": t.Session,
			"start":   t.Start,
			"end":     end,
			"state":   string(t.State),
		}
		if t.Text != nil {
			row["text"] = *t.Text
		}
		if t.Reply != nil {
			row["reply"] = *t.Reply
		}
		if t.TextCut != nil {
			row["text_cut"] = *t.TextCut
		}
		if t.ReplyCut != nil {
			row["reply_cut"] = *t.ReplyCut
		}
		if t.Dir != nil {
			row["dir"] = *t.Dir
		}
		if t.LastSeen != nil {
			row["last_seen"] = *t.LastSeen
		}
		out = append(out, row)
	}
	return out
}

func readMessageInto(entry *cachedSheet, id string, data []byte) {
	state, err := maxkit.ParseMessageState(data)
	if err != nil {
		entry.errors = append(entry.errors, "读不懂 fact-message")
		return
	}
	if err := state.Validate(); err != nil {
		entry.errors = append(entry.errors, "fact-message："+kit.AsError(err).Message)
		return
	}
	dir := state.Directory()
	for _, e := range dir.Errors {
		entry.errors = append(entry.errors, fmt.Sprintf("读不懂 fact-message 的 %s 目录", e.Extension))
	}
	report := webkit.Object{
		"machine":     id,
		"local":       false,
		"turns_at":    nil,
		"turns":       nil,
		"sessions_at": nil,
		"sessions":    nil,
	}
	if turns, ok := dir.Turns[id]; ok {
		report["turns_at"] = turns.SeenAt
		report["turns"] = turnObjects(turns.Turns)
	}
	if sessions, ok := dir.Sessions[id]; ok {
		report["sessions_at"] = sessions.SeenAt
		report["sessions"] = sessionObjects(sessions.Sessions)
	}
	entry.report = report
}

func readCardsFact(repo *kit.Git, m *multi.Manifest) ([]webkit.Object, bool) {
	data, err := m.ReadFact(repo, "card")
	if err != nil {
		return nil, false
	}
	var payload struct {
		Format int   `json:"format"`
		Cards  []any `json:"cards"`
	}
	if kit.Decode(data, &payload) != nil || payload.Format != 2 {
		return nil, false
	}
	out := make([]webkit.Object, 0, len(payload.Cards))
	for _, item := range payload.Cards {
		if card := webkit.Obj(item); card != nil {
			cloned := maps.Clone(card)
			cloned["machine"] = m.Machine
			out = append(out, cloned)
		}
	}
	return out, true
}

func decodeSheet(repo *kit.Git, parsed *multi.Sheet, loadErr error) *cachedSheet {
	entry := &cachedSheet{}
	if loadErr != nil {
		entry.errors = append(entry.errors, "读不懂现状单："+kit.AsError(loadErr).Message)
		return entry
	}
	if parsed.Forgotten != nil {
		entry.forgotten = true
		return entry
	}
	if parsed.Unsupported != nil {
		entry.errors = append(entry.errors, fmt.Sprintf("现状单格式 %d 不受支持", parsed.Unsupported.Format))
		return entry
	}
	m := parsed.Active
	if _, ok := m.Facts["message"]; ok {
		if bytes, err := m.ReadFact(repo, "message"); err != nil {
			entry.errors = append(entry.errors, kit.AsError(err).Message)
		} else {
			readMessageInto(entry, m.Machine, bytes)
		}
	}
	if _, ok := m.Facts["card"]; ok {
		if cards, ok := readCardsFact(repo, m); ok {
			entry.cards = cards
		} else {
			entry.errors = append(entry.errors, "读不懂 fact-card，需要任务卡格式 2")
		}
	}
	entry.manifest = m
	return entry
}

func (s *sheets) read(repo *kit.Git, refs map[string]string) (*machinesView, error) {
	byID := map[string]string{}
	var ids []string
	for name, oid := range refs {
		if id := multi.Machine(name); id != nil {
			byID[*id] = oid
			ids = append(ids, *id)
		}
	}
	slices.Sort(ids)

	var missing []string
	for _, id := range ids {
		oid := byID[id]
		if s.entries[oid] == nil {
			missing = append(missing, oid)
		}
	}
	if len(missing) > 0 {
		if err := s.raw.Load(repo, missing); err != nil {
			return nil, err
		}
		for _, oid := range missing {
			if s.entries[oid] == nil {
				s.entries[oid] = decodeSheet(repo, s.raw.Parsed[oid], s.raw.Errors[oid])
			}
		}
	}

	view := &machinesView{
		forgotten: map[string]bool{},
		rows:      []webkit.Object{},
		reported:  []webkit.Object{},
		cards:     []webkit.Object{},
		errors:    []webkit.Object{},
	}
	for _, id := range ids {
		entry := s.entries[byID[id]]
		if entry.forgotten {
			view.forgotten[id] = true
			continue
		}
		row := webkit.Object{"machine": id}
		if m := entry.manifest; m != nil {
			if m.Machine == id {
				row = webkit.Object{
					"machine": id,
					"name":    m.Name,
					"site":    m.Site,
					"written": m.Written,
					"main":    m.Main,
				}
				view.active = append(view.active, m)
				view.reported = append(view.reported, entry.report)
				view.cards = append(view.cards, entry.cards...)
			} else {
				view.errors = append(view.errors, sheetError(id, "现状单机器号与引用不一致"))
			}
		}
		view.rows = append(view.rows, row)
		for _, msg := range entry.errors {
			view.errors = append(view.errors, sheetError(id, msg))
		}
	}
	return view, nil
}
