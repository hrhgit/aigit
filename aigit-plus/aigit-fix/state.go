package main

import (
	"encoding/json/jsontext"
	"maps"
	"reflect"
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func newJob(source, origin string) *job {
	return &job{Source: source, Origin: origin, Since: now(), State: "waiting"}
}

func (s *service) merge(source string, r report) error {
	groups := map[string][]item{}
	for _, it := range r.Items {
		if it.Key == "" || it.About == (about{}) || !slices.Contains([]string{"know", "act", "fix"}, it.Need) {
			return kit.Errorf("protocol", "问题缺少编号、来源或处理方式")
		}
		id := source + ":" + it.Key
		if it.Need == "fix" && it.About.Landing != "" && !it.Flaky {
			// 派卡按落地合并。仅通知时按文件分别找本目录的负责人。
			owner := s.state.Jobs[it.About.Landing]
			if s.dispatch || owner != nil && (owner.Handoff != nil || owner.Card != nil) {
				id = it.About.Landing
			}
		}
		if it.About.Change != "" {
			id += "@" + it.About.Change
		}
		if it.About.Dir != "" {
			id += "@" + it.About.Dir
		}
		groups[id] = append(groups[id], it)
	}
	for id, j := range s.state.Jobs {
		if j.Source != source {
			continue
		}
		if j.ReplayClear {
			if r.Recovery != "replay" {
				delete(s.state.Jobs, id)
				continue
			}
			j.ReplayClear = false
		}
		if _, ok := groups[id]; !ok && j.Handoff == nil {
			j.Resolved = true
		}
	}
	for id, items := range groups {
		it := items[0]
		j := s.state.Jobs[id]
		if j == nil || j.Resolved && j.Handoff == nil && j.TellDir == nil {
			j = newJob(source, it.About.Landing)
			s.state.Jobs[id] = j
		}
		if j.Handoff != nil {
			continue
		}
		if j.Source != source {
			return kit.Errorf("source", "落地已由另一个来源报告")
		}
		if it.Version != "" || it.Level == 0 && j.isNotice() && !reflect.DeepEqual(j.Items, items) {
			j.State = "waiting"
		}
		j.Resolved = false
		j.Main = s.main
		var checks []jsontext.Value
		for _, v := range items {
			checks = append(checks, v.Checks...)
		}
		if !reflect.DeepEqual(checks, j.Checks) || len(j.Items) == 0 || it.Also != j.Items[0].Also {
			j.Checked = nil
			j.VerifiedMain = ""
			j.Other = it.Also
		}
		j.Items = items
		j.Checks = checks
	}
	if source == "test" {
		s.state.replaceFailures(r, groups)
	}
	s.state.Seq[source] = r.Seq
	return nil
}

// 同一块连续失败期间沿用首次报告的序号，查到肇因前后用同一个编号。
func (s *snapshot) replaceFailures(r report, groups map[string][]item) {
	byBlock := map[string][]string{}
	for id, items := range groups {
		for _, it := range items {
			if it.Need == "fix" && !it.Flaky {
				byBlock[it.Block] = append(byBlock[it.Block], id)
			}
		}
	}
	previous := map[string]uint64{}
	for _, f := range s.Failures {
		previous[f.BlockKey] = f.Episode
	}
	for i, f := range r.Failures {
		episode, ok := previous[f.BlockKey]
		if !ok {
			episode = r.Seq
		}
		r.Failures[i].Episode = episode
		ids := byBlock[f.BlockKey]
		slices.Sort(ids)
		r.Failures[i].Jobs = ids
	}
	s.Failures = r.Failures
}

func (f failure) key() string {
	return "test:" + strconv.FormatUint(f.Episode, 10) + ":" + f.BlockKey
}

type watchFailure struct {
	failure
	Keys    []string `json:"keys"`
	Claimed bool     `json:"claimed"`
}

func (s *snapshot) watchFailures() []watchFailure {
	failures := make([]watchFailure, len(s.Failures))
	for i, f := range s.Failures {
		row := watchFailure{failure: f, Keys: []string{f.key()}}
		// 只查这份报告关联的修复。下一份报告到达前，复查可能已确认修好。
		for _, id := range f.Jobs {
			j := s.Jobs[id]
			if j == nil || j.Resolved {
				row.Unverified = true
				continue
			}
			row.Keys = append(row.Keys, "fix:"+id)
			if j.State != "stuck" || j.Address != "" || j.Card != nil || j.TellDir != nil || j.Handoff != nil || j.Reason == "unverified" {
				row.Claimed = true
			}
		}
		failures[i] = row
	}
	return failures
}

func (s *service) status(app *kit.App, source string) error {
	if err := s.load(); err != nil {
		return err
	}
	reg, err := s.git.CheckPoints("fix", []kit.Point{kit.Status}, "aigit fix install", guardPoint, kit.ConfigEntry{Key: kit.DaemonPrefix + "fix", Value: kit.DaemonProtocol})
	if err != nil {
		return err
	}
	var alarms, notes, held []reply
	var lines []string
	jobs := map[string]*job{}
	told := map[string][]string{}
	for _, id := range slices.Sorted(maps.Keys(s.state.Jobs)) {
		j := s.state.Jobs[id]
		if source != "" && j.Source != source {
			continue
		}
		if j.ReplayClear || j.Resolved && j.TellDir == nil {
			continue
		}
		jobs[id] = j
		j.Overdue = !j.Resolved && j.Handed > 0 && now()-j.Handed >= 600
		lines = append(lines, id+"  "+j.State+" "+j.Reason)
		if j.Overdue || j.State == "stuck" {
			kind, text, since := "repair_stuck", "修复未交出去："+j.Reason, j.Since
			if j.Overdue {
				kind, text, since = "repair_timeout", "交出修复已满 10 分钟", j.Handed
			}
			if j.Reason == "no_host" {
				kind, text = "repair_no_host", "找不到宿主，可设置 aigit-fix.fixer"
			}
			if j.Reason == "no_dispatch" {
				text = "原会话不可用，未启用派工"
			}
			alarms = append(alarms, reply{"kind": kind, "text": text + "（" + id + "）", "since": since, "dir": j.TellDir})
			lines = append(lines, text)
		}
		if j.TellDir != nil {
			dir := *j.TellDir
			told[dir] = append(told[dir], j.SentKey)
		}
		for _, it := range j.Items {
			n := reply{
				"change": j.Target.Change, "key": it.Key, "sent": j.State == "told", "tell_key": it.Key, "block_key": it.Block, "display_name": it.Display,
				"culprit_commit": j.Origin, "culprit_change": j.Target.Change,
				"dir": j.Target.Dir, "paths": it.Paths, "text": it.Text,
				"reason": j.Reason, "since": j.Since, "todo": it.Need != "know",
			}
			if j.Target.Reason == "dir_gone" {
				n["dir"] = nil
			}
			if j.TellDir != nil {
				n["target_dir"] = *j.TellDir
				n["confirmed_main"] = j.Confirmed
				notes = append(notes, n)
			}
			if j.State == "stuck" && !j.Resolved {
				held = append(held, n)
			}
		}
	}
	for _, keys := range told {
		slices.Sort(keys)
	}
	var failures []watchFailure
	if source == "test" || source == "" {
		failures = s.state.watchFailures()
	}
	app.Say(reply{"failures": failures, "seq": s.state.Seq[source], "told_keys": told, "ok": true, "installed": reg.Complete, "registration": reg, "jobs": jobs, "notifications": notes, "held": held, "alarms": alarms}, strings.Join(lines, "\n"))
	return nil
}
