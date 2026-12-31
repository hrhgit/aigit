package main

import (
	"bytes"
	"cmp"
	"encoding/hex"
	"encoding/json/jsontext"
	"fmt"
	"maps"
	"math"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const factsRef = "refs/aigit/facts/card"

type remoteCard struct {
	card
	Auto        bool     `json:"auto"`
	Last        int64    `json:"last"`
	Actual      []string `json:"actual"`
	ActualTotal int      `json:"actual_total"`
	Landed      []string `json:"landed"`
	Live        []string `json:"live_landings"`
	Pending     []string `json:"pending"`
	ResultFrom  *string  `json:"result_from"`
	Running     *bool    `json:"running"`
}

type facts struct {
	Format   uint32       `json:"format"`
	Revision uint64       `json:"revision" kit:"optional"`
	Cards    []remoteCard `json:"cards"`
	Relay    *mail        `json:"relay"`
	Append   bool         `json:"session_append" kit:"optional"`
}

func validHex(id string, size int) bool {
	_, err := hex.DecodeString(id)
	return err == nil && len(id) == size
}

func parseFacts(data []byte, machine string) (facts, error) {
	var f facts
	err := kit.Decode(data, &f)
	if f.Format != 2 && jsontext.Value(data).IsValid() {
		return f, kit.Errorf("format", "不支持的任务卡事实格式")
	}
	if err != nil {
		return f, err
	}
	for i := range f.Cards {
		row := &f.Cards[i]
		c := &row.card
		if c.Format != 2 || !validHex(c.ID, 8) {
			return f, kit.Errorf("format", "任务卡格式或卡号有误")
		}
		if err := c.validate(); err != nil {
			return f, err
		}
		c.machine = &machine
		c.Auto = row.Auto
		c.last = row.Last
		c.running = row.Running
		c.actual = row.Actual
		c.actualTotal = row.ActualTotal
		c.landed = row.Landed
		c.live = row.Live
		c.pending = row.Pending
		c.fromReply = value(row.ResultFrom) == "reply"
	}
	return f, nil
}

func readFacts(path, id string) (facts, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return facts{}, err
	}
	return parseFacts(data, id)
}

func (cs *cards) loadFacts() error {
	box, err := cs.outbox()
	if err != nil {
		return err
	}
	cs.outgoing = box
	root := filepath.Join(cs.root, "received")
	entries, err := os.ReadDir(root)
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		return err
	}
	var present []string
	err = readJSON(filepath.Join(root, "present"), &present)
	if err != nil && !os.IsNotExist(err) {
		return err
	}
	all := os.IsNotExist(err)
	for _, e := range entries {
		id, ok := strings.CutSuffix(e.Name(), ".json")
		if !ok {
			continue
		}
		f, err := readFacts(filepath.Join(root, e.Name()), id)
		if err != nil {
			msg := fmt.Sprintf("%s：%v", id, err)
			warn(nil, "%s", msg)
			cs.problems = append(cs.problems, msg)
			continue
		}
		available := all || slices.Contains(present, id)
		if available {
			cs.appendWorkers[id] = f.Append
			cs.mail[id] = value(f.Relay)
		}
		for i := range f.Cards {
			c := &f.Cards[i].card
			if !available {
				if c.To == nil {
					continue
				}
				c.unavailable = true
				c.running = nil
			}
			cs.items = append(cs.items, c)
		}
	}
	return nil
}

func storeFacts(dir, id, oid string, data []byte) error {
	if data == nil {
		return kit.Errorf("git", "找不到任务卡快照 %s", oid)
	}
	incoming, err := parseFacts(data, id)
	if err != nil {
		return err
	}
	if incoming.Revision == 0 {
		return kit.Errorf("format", "任务卡快照缺少有效的 revision")
	}
	path := filepath.Join(dir, id+".json")
	previous, err := os.ReadFile(path)
	if err == nil {
		if bytes.Equal(previous, data) {
			return nil
		}
		current, err := parseFacts(previous, id)
		if err != nil {
			return err
		}
		if current.Revision > 0 && incoming.Revision <= current.Revision {
			return kit.Errorf("stale_snapshot", "任务卡快照早于或重复使用了已收到的版本号")
		}
	} else if !os.IsNotExist(err) {
		return err
	}
	return kit.WriteFileAtomic(path, data, false)
}

func (r repository) receive(src sources) (object, error) {
	var ids []string
	for id, oid := range src {
		if !validHex(id, 32) {
			return nil, kit.Errorf("machine", "机器号有误")
		}
		if kit.ValidOID(oid) {
			ids = append(ids, oid)
		}
	}
	ids = sortedUnique(ids)
	data, err := r.git.Objects(ids)
	if err != nil {
		return nil, err
	}
	blobs := map[string][]byte{}
	for i, oid := range ids {
		blobs[oid] = data[i]
	}
	lock, err := r.lock()
	if err != nil {
		return nil, err
	}
	defer lock.Unlock()
	dir := filepath.Join(r.root, "received")
	if err = os.MkdirAll(dir, 0777); err != nil {
		return nil, err
	}
	var problems []object
	report := func(id string, err error) {
		if err != nil {
			e := kit.AsError(err)
			problems = append(problems, object{"machine": id, "error": e.Code, "text": e.Message})
		}
	}
	machines := slices.Sorted(maps.Keys(src))
	for _, id := range machines {
		oid := src[id]
		report(id, storeFacts(dir, id, oid, blobs[oid]))
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		return nil, err
	}
	for _, e := range entries {
		if id, ok := strings.CutSuffix(e.Name(), ".json"); ok {
			if _, present := src[id]; !present {
				_, err := readFacts(filepath.Join(dir, e.Name()), id)
				report(id, err)
			}
		}
	}
	path := filepath.Join(dir, "present")
	present := encode(machines)
	if old, _ := os.ReadFile(path); !bytes.Equal(old, present) {
		if err = kit.WriteFileAtomic(path, present, false); err != nil {
			return nil, err
		}
	}
	return object{"sources": len(src), "peer_errors": problems}, nil
}

func limitText(v any) any {
	switch x := v.(type) {
	case string:
		return clip(x, 1000)
	case object:
		for key, item := range x {
			x[key] = limitText(item)
		}
	case []any:
		for i, item := range x {
			x[i] = limitText(item)
		}
	}
	return v
}

func (cs *cards) rows() []object {
	needed := map[string]bool{}
	for _, c := range cs.items {
		if c.State != closed {
			for _, ref := range c.After {
				id, _ := cutAfter(ref)
				needed[id] = true
			}
		}
	}
	cutoff := now() - 14*86400
	var local []*card
	for _, c := range cs.items {
		if c.machine == nil && (c.State != closed || c.To != nil || needed[c.ID] || c.last >= cutoff) {
			local = append(local, c)
		}
	}
	slices.SortFunc(local, func(a, b *card) int {
		return cmp.Or(cmp.Compare(b.last, a.last), cmp.Compare(b.Start, a.Start), strings.Compare(a.ID, b.ID))
	})
	var rows []object
	for _, c := range local {
		row := c.summary()
		if c.here() && c.State != closed {
			row["running"] = nil
			if busy, err := cs.running(c); err == nil {
				row["running"] = busy
			}
		}
		delete(row, "machine")
		delete(row, "dispatch_revision")
		row["actual"] = c.actual[:min(100, len(c.actual))]
		row = asObject(row)
		if c.To == nil {
			limitText(row)
		}
		rows = append(rows, row)
	}
	return rows
}

func (cs *cards) publish() (object, error) {
	rows := cs.rows()
	snapshot := object{"format": 2, "cards": rows, "relay": asObject(cs.outgoing.mail), "session_append": true}
	path := filepath.Join(cs.root, "published-revision")
	var rev uint64
	if err := readJSON(path, &rev); err != nil && !os.IsNotExist(err) {
		return nil, err
	}
	previous, err := cs.git.ReadRef(factsRef)
	if err != nil {
		return nil, err
	}
	if previous != nil {
		data, err := cs.git.Run(nil, "cat-file", "blob", *previous)
		if err != nil {
			return nil, err
		}
		var old struct {
			Revision *uint64 `json:"revision"`
		}
		if kit.Decode(data, &old) == nil && value(old.Revision) > 0 && *old.Revision >= rev {
			rev = *old.Revision
			snapshot["revision"] = rev
			var prior object
			if kit.Decode(data, &prior) == nil && bytes.Equal(encode(prior), encode(snapshot)) {
				return object{"oid": *previous, "changed": false, "count": len(rows)}, nil
			}
		}
	}
	if rev == math.MaxUint64 {
		return nil, kit.Errorf("format", "任务卡快照序号已用尽")
	}
	rev++
	snapshot["revision"] = rev
	oid, err := cs.git.WriteBlob(encode(snapshot))
	if err != nil {
		return nil, err
	}
	if err = kit.WriteFileAtomic(path, encode(rev), false); err != nil {
		return nil, err
	}
	if _, err = cs.git.Run(nil, "update-ref", factsRef, oid); err != nil {
		return nil, err
	}
	return object{"oid": oid, "changed": true, "count": len(rows)}, nil
}

func (cs *cards) updateFacts(h *history) {
	err := h.collect(cs)
	if err == nil {
		_, err = cs.publish()
	}
	if err != nil {
		warn(err, "更新任务卡事实失败：%v", err)
	}
}
