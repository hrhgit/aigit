package main

import (
	"maps"
	"os"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func last(values []string) string {
	if len(values) == 0 {
		return ""
	}
	return values[len(values)-1]
}

// 一次读取落地说明，再向中心批量查询目录的当前归属。
func (s *service) locate(jobs map[string]*job) error {
	origins := map[string]bool{}
	changes := map[string]bool{}
	for _, j := range jobs {
		if j.Origin != "" {
			origins[j.Origin] = true
		} else if len(j.Items) > 0 {
			a := j.Items[0].About
			j.Target = target{Dir: a.Dir, Change: a.Change}
			if a.Change != "" {
				changes[a.Change] = true
			}
		}
	}
	lookup := map[string]target{}
	if len(origins) > 0 {
		ids := slices.Sorted(maps.Keys(origins))
		objects, err := s.git.Objects(ids)
		if err != nil {
			return err
		}
		for i, raw := range objects {
			_, msg, _ := strings.Cut(string(raw), "\n\n")
			t := target{Change: last(kit.Trailers(msg, "Aigit-Change")), Agent: last(kit.Trailers(msg, "Aigit-Agent"))}
			if t.Change == "" {
				t.Reason = "external_commit"
			} else {
				changes[t.Change] = true
			}
			lookup[ids[i]] = t
		}
	}
	type location struct {
		Error string `json:"error" kit:"optional"`
		Dir   *struct {
			Path *string `json:"path"`
			Gone *bool   `json:"gone"`
		} `json:"dir"`
	}
	dirs := map[string]location{}
	if len(changes) > 0 {
		ids := slices.Sorted(maps.Keys(changes))
		var result struct {
			Changes []location `json:"changes"`
		}
		if err := kit.Request(s.git.CommonDir, reply{"op": "changes", "ids": ids, "with": []string{"dir"}}, &result); err != nil {
			return err
		}
		if len(result.Changes) != len(ids) {
			return kit.Errorf("protocol", "改动查询结果不完整")
		}
		for i, v := range result.Changes {
			dirs[ids[i]] = v
		}
	}
	for _, j := range jobs {
		if j.Origin != "" {
			j.Target = lookup[j.Origin]
		}
		t := &j.Target
		if t.Change == "" {
			continue
		}
		found := dirs[t.Change]
		dir := found.Dir
		if dir != nil && dir.Path != nil {
			t.Dir = *dir.Path
		}
		switch {
		case dir == nil:
			t.Reason = "dir_unknown"
		case dir.Gone == nil:
			t.Reason = "dir_remote"
		case *dir.Gone:
			t.Reason = "dir_gone"
		case t.Dir == "":
			t.Reason = "dir_unknown"
		}
		if len(j.Items) > 0 && j.Items[0].Runner && (found.Error == "not_found" || t.Reason == "dir_remote") {
			t.Reason = "elsewhere"
		}
	}
	return nil
}

func (j *job) stuck(reason string) {
	j.State = "stuck"
	j.Reason = reason
}

func (j *job) clear() error {
	if j.TellDir == nil {
		return nil
	}
	dir := *j.TellDir
	if _, err := os.Stat(dir); !os.IsNotExist(err) {
		if err := kit.Aigit(dir, &struct{}{}, "agent", "tell", "--key", j.SentKey, "--clear", "--json"); err != nil {
			return err
		}
	}
	j.TellDir = nil
	j.Pending = false
	j.Checking = false
	j.SentKey = ""
	j.SentText = ""
	j.Confirmed = ""
	return nil
}

func (s *service) process(source string) error {
	notices := map[string]*job{}
	active := map[string]*job{}
	lookup := map[string]*job{}
	for id, j := range s.state.Jobs {
		if source != "" && j.Source != source {
			continue
		}
		if j.isNotice() {
			if !j.ReplayClear && (j.Resolved || j.Main == s.main) {
				notices[id] = j
				if !j.Resolved {
					lookup[id] = j
				}
			}
			continue
		}
		if j.Resolved {
			if j.TellDir != nil && s.current() {
				if err := j.clear(); err != nil {
					j.stuck("clear_failed")
					continue
				}
			}
			j.State = "resolved"
			if j.Card == nil && j.Handoff == nil && j.Address == "" && j.Checked == nil && j.TellDir == nil {
				delete(s.state.Jobs, id)
			}
			continue
		}
		if j.Handoff == nil && j.Main != s.main && (!s.dispatch || !j.Items[0].Recheck) {
			continue
		}
		active[id] = j
		if j != s.located && (j.Handoff != nil || !j.Items[0].Checking) {
			lookup[id] = j
		}
	}
	if err := s.locate(lookup); err != nil {
		return err
	}
	for _, id := range slices.Sorted(maps.Keys(active)) {
		j := active[id]
		if !s.current() {
			break
		}
		if err := s.route(id, j); err != nil {
			if err == errChanged {
				return nil
			}
			if s.lock == nil {
				return err
			}
			code := kit.AsError(err).Code
			if code == "plugin_not_found" {
				code = "no_agent"
			}
			j.stuck(code)
		}
	}
	return s.deliverNotices(source, notices)
}

func (s *service) route(id string, j *job) error {
	j.Reason = ""
	j.State = "waiting"
	var it item
	if h := j.Handoff; h != nil {
		active, err := s.active(h)
		if err != nil || !active || h.Verifying {
			return err
		}
		it = item{Key: "fix:" + id, Text: h.Text, Paths: h.Paths, Need: "fix", Recheck: true}
	} else {
		it = j.Items[0]
		if it.Checking {
			if j.TellDir != nil && !j.Checking && j.Confirmed != "" {
				if err := kit.Aigit(*j.TellDir, &struct{}{}, "agent", "tell", "--key", j.SentKey, "--checking", "--json"); err != nil {
					return err
				}
				j.Checking = true
			}
			return nil
		}
	}
	if it.Need == "know" && len(it.Paths) == 0 && it.About.Dir == "" {
		j.stuck("no_paths")
		return nil
	}
	assignable := it.Need == "fix" && it.Recheck && s.dispatch
	if j.Target.Reason == "elsewhere" {
		j.State = "elsewhere"
		return nil
	}
	if j.Target.Reason != "" && !it.Flaky && j.Card == nil {
		j.stuck(j.Target.Reason)
		return nil
	}
	if j.Handoff == nil && assignable && j.VerifiedMain != s.main {
		state, err := s.verify(j, "")
		if err != nil {
			return err
		}
		if !s.current() {
			return nil
		}
		if state == "fixed" {
			j.Resolved = true
			return j.clear()
		}
		if state != "broken" {
			j.stuck("unverified")
			return nil
		}
		j.VerifiedMain = s.main
	}
	if j.Handoff == nil {
		for _, extra := range j.Items[1:] {
			it.Text += "\n" + extra.Text
			it.Paths = append(it.Paths, extra.Paths...)
		}
		if it.Need == "fix" && it.Anchor == "" {
			it.Anchor = j.Main
		}
		if assignable {
			it.Key = "fix:" + id
			it.Anchor = s.main
			it.Text += "\n动手前和落地前运行 aigit fix guard " + id + " --json。fixed 表示已经修好，有 handoff 时按里面的说明继续。"
		}
		if j.Other != "" {
			it.Text += "\n合起来才失败，另一次落地 " + j.Other + "。请核对两边的意图和测试。"
		}
	}
	if j.Card != nil {
		j.State = "assigned"
		if j.Watched {
			return nil
		}
		return s.updateCard(j, it)
	}
	if j.Address == "" && !it.Flaky && j.Other == "" {
		resume, err := s.author(j, it)
		if err != nil || !resume {
			return err
		}
		if assignable {
			j.Address = j.Target.Agent
		}
	}
	if !assignable {
		j.stuck("no_dispatch")
		return nil
	}
	return s.assign(id, j, it)
}

func (s *service) assign(id string, j *job, it item) error {
	host, _, _ := strings.Cut(j.Target.Agent, "/")
	if len(s.fixer) > 0 {
		host = s.fixer[0]
	}
	if j.Address == "" {
		j.Address = host
	}
	// 只有明确回答没有可续会话，才改用宿主开新卡。回执丢失重用同一个地址和键。
	for j.Address != "" {
		if err := s.save(); err != nil {
			return err
		}
		if !s.current() {
			return nil
		}
		var result struct {
			Card    *string `json:"card" kit:"nullable"`
			Watched bool    `json:"watched" kit:"optional"`
		}
		args := []string{"card", "follow-up", "--agent", j.Address, "--key", it.Key, "--text", it.Text}
		if j.Source == "test" && !it.Flaky {
			for _, f := range s.state.Failures {
				if slices.Contains(f.Jobs, id) {
					args = append(args, "--watch-key", f.key())
				}
			}
		}
		err := kit.Aigit(s.git.CommonDir, &result, append(args, "--json")...)
		if err != nil {
			return err
		}
		if result.Card != nil {
			j.Card = result.Card
			j.Watched = result.Watched
			j.State = "assigned"
			if j.Handed == 0 {
				j.Handed = now()
			}
			j.SentText = it.Text
			return s.save()
		}
		if !strings.Contains(j.Address, "/") {
			break
		}
		j.Address = host
	}
	j.stuck("no_host")
	return nil
}
