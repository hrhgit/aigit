package main

import (
	"cmp"
	"fmt"
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

const commitBatch = 200

type commitMeta struct {
	time    int64
	machine string
	agent   string
	change  string
	version string
}

func lastNonEmptyTrailer(body, key string) string {
	list := kit.Trailers(body, key)
	if len(list) == 0 {
		return ""
	}
	return list[len(list)-1]
}

func parseCommitRecord(record string) (string, commitMeta, bool) {
	id, rest, ok := strings.Cut(record, "\x1f")
	if !ok || id == "" {
		return "", commitMeta{}, false
	}
	timeStr, body, ok := strings.Cut(rest, "\x1f")
	if !ok {
		return "", commitMeta{}, false
	}
	at, err := strconv.ParseInt(timeStr, 10, 64)
	if err != nil {
		return "", commitMeta{}, false
	}
	machine := ""
	if raw := lastNonEmptyTrailer(body, "Aigit-Machine"); raw != "" {
		if fields := strings.Fields(raw); len(fields) > 0 {
			machine = fields[0]
		}
	}
	version := lastNonEmptyTrailer(body, "Aigit-Version")
	if !kit.ValidOID(version) {
		version = ""
	}
	return id, commitMeta{
		time:    at,
		machine: machine,
		agent:   lastNonEmptyTrailer(body, "Aigit-Agent"),
		change:  lastNonEmptyTrailer(body, "Aigit-Change"),
		version: version,
	}, true
}

func openTitle(info webkit.Object) string {
	files := webkit.StringsOf(info["files"])
	shown := files[:min(len(files), 2)]
	text := strings.Join(shown, "、")
	if total, ok := webkit.Integer(info["files_total"]); ok && total > 2 {
		text += fmt.Sprintf(" 等 %d 个文件", total)
	}
	return text
}

type history struct {
	head     string
	line     []string
	metadata map[string]commitMeta
	commits  map[string]webkit.Object
}

func newHistory() history {
	return history{
		metadata: map[string]commitMeta{},
		commits:  map[string]webkit.Object{},
	}
}

func (h *history) load(repo *kit.Git, ids []string) error {
	missing := map[string]bool{}
	for _, id := range ids {
		if _, ok := h.metadata[id]; !ok {
			missing[id] = true
		}
	}
	for batch := range slices.Chunk(webkit.SortedKeys(missing), commitBatch) {
		args := append([]string{"log", "--no-walk=unsorted", "--ignore-missing", "-z", "--format=%H%x1f%ct%x1f%B"}, batch...)
		out, err := repo.Run(nil, args...)
		if err != nil {
			return err
		}
		for record := range strings.SplitSeq(string(out), "\x00") {
			if id, meta, ok := parseCommitRecord(record); ok {
				h.metadata[id] = meta
			}
		}
	}
	return nil
}

func (h *history) read(repo *kit.Git, shared string, since int64, machines *machinesView) (map[string]*webkit.Change, error) {
	if h.head != shared {
		if shared != "" {
			out, err := repo.Run(nil, "rev-list", "--first-parent", fmt.Sprintf("--since=@%d", since), shared)
			if err != nil {
				return nil, err
			}
			line := strings.Fields(string(out))
			slices.Reverse(line)
			h.line = line
		} else {
			h.line = nil
		}
		if err := h.load(repo, h.line); err != nil {
			return nil, err
		}
		h.head = shared
	}
	kept := h.line[:0]
	for _, id := range h.line {
		if meta, ok := h.metadata[id]; ok && meta.time >= since {
			kept = append(kept, id)
		}
	}
	h.line = kept

	var open, versions []string
	for _, m := range machines.active {
		for _, cid := range webkit.SortedKeys(m.Offer.Changes) {
			if latest := m.Offer.Changes[cid].Latest; latest != nil && *latest != "" {
				open = append(open, *latest)
			}
		}
	}
	for _, id := range h.line {
		if v := h.metadata[id].version; v != "" {
			versions = append(versions, v)
		}
	}
	for _, v := range open {
		if kit.ValidOID(v) {
			versions = append(versions, v)
		}
	}
	if err := h.load(repo, versions); err != nil {
		return nil, err
	}

	wanted := map[string]bool{}
	for _, id := range h.line {
		wanted[id] = true
	}
	for _, id := range open {
		if _, ok := h.metadata[id]; ok {
			wanted[id] = true
		}
	}
	for _, card := range machines.cards {
		for _, id := range webkit.StringsOf(card["landed"]) {
			wanted[id] = true
		}
	}
	webkit.LoadCommits(repo, h.commits, wanted)

	changes := map[string]*webkit.Change{}
	for _, id := range h.line {
		h.recordLanding(changes, id, machines.forgotten)
	}
	for _, m := range machines.active {
		h.recordOpen(changes, m, &machines.errors)
	}
	return changes, nil
}

func (h *history) recordLanding(changes map[string]*webkit.Change, id string, forgotten map[string]bool) {
	commit, ok := h.metadata[id]
	if !ok {
		return
	}
	var version commitMeta
	hasVersion := false
	if commit.version != "" {
		version, hasVersion = h.metadata[commit.version]
	}
	made := commit.time
	if hasVersion {
		made = version.time
	}
	agent := cmp.Or(commit.agent, version.agent)
	machine := cmp.Or(commit.machine, version.machine)
	// 旧落地仍在主干，别让共用整理把注销的机器补回名单。
	if machine != "" && forgotten[machine] {
		agent, machine = "", ""
	}
	key := cmp.Or(commit.change, id)
	c := changes[key]
	if c == nil {
		c = &webkit.Change{
			Title:    webkit.Str(h.commits[id]["subject"]),
			Start:    made,
			Last:     made,
			Open:     false,
			Versions: map[string]int64{},
		}
		changes[key] = c
	}
	mCopy := machine
	c.Machine = &mCopy
	c.Agent = agent
	c.Last = commit.time
	if commit.version != "" {
		c.Versions[commit.version] = made
	}
	c.Landings = append(c.Landings, webkit.Landing{
		Commit: id,
		Agent:  agent,
		At:     commit.time,
		Made:   made,
	})
}

func (h *history) recordOpen(changes map[string]*webkit.Change, m *multi.Manifest, errors *[]webkit.Object) {
	for _, id := range webkit.SortedKeys(m.Offer.Changes) {
		entry := m.Offer.Changes[id]
		var oid string
		var version commitMeta
		hasVersion := false
		if entry.Latest != nil {
			oid = *entry.Latest
			version, hasVersion = h.metadata[oid]
		}
		c := changes[id]
		if c == nil {
			c = &webkit.Change{Open: true, Versions: map[string]int64{}}
			changes[id] = c
		}
		c.Open = true
		mCopy := m.Machine
		c.Machine = &mCopy
		if oid != "" && hasVersion {
			c.Title = openTitle(h.commits[oid])
			c.Agent = version.agent
			if len(c.Landings) == 0 {
				c.Start = version.time
			}
			c.Last = version.time
			c.Versions[oid] = version.time
		} else {
			*errors = append(*errors, sheetError(m.Machine, fmt.Sprintf("改动 %s 缺少版本提交", id)))
		}
	}
}
