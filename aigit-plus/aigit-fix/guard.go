package main

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"maps"
	"os"
	"path/filepath"
	"slices"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (s *service) active(h *handoff) (bool, error) {
	if h.After == "" {
		return true, nil
	}
	return s.git.IsAncestor(h.After, s.main)
}

func (s *service) transfer(cmd, by string, data []byte) (reply, error) {
	var h handoff
	if err := kit.Decode(data, &h); err != nil {
		return nil, err
	}
	if h.Version != 1 || h.Key == "" {
		return nil, kit.Errorf("protocol", "交接需要 version 1 和编号")
	}
	result := reply{"dirs": []string{}}
	for id, j := range s.state.Jobs {
		if j.By != by || j.Handoff == nil || j.Handoff.Key != h.Key {
			continue
		}
		if cmd == "release" {
			if j.Resolved {
				return result, nil
			}
			active, err := s.active(j.Handoff)
			if err != nil {
				return nil, err
			}
			if active {
				j.Resolved = true
				j.Abandoned = h.Abandoned
			} else if len(j.Items) == 0 {
				delete(s.state.Jobs, id)
			} else {
				j.Handoff = nil
				j.By = ""
			}
			return result, nil
		}
		if id != h.Origin {
			return nil, kit.Errorf("repair_key", "接手编号已有别的来源")
		}
		if j.Resolved {
			return result, nil
		}
	}
	if cmd == "release" {
		return result, nil
	}
	for _, oid := range []string{h.Origin, h.After} {
		if oid == "" && h.Origin != "" {
			continue
		}
		if !kit.ValidOID(oid) {
			return nil, kit.Errorf("repair_commit", "需要完整的提交号")
		}
		if got, err := s.git.Commit(oid); err != nil || got != oid {
			return nil, kit.Errorf("repair_commit", "本机找不到提交 %s", oid)
		}
	}
	// 接手后改用一份交回说明，撤掉按文件分送的旧待办。
	for id, prev := range s.state.Jobs {
		if id != h.Origin && prev.Origin == h.Origin && len(prev.Items) > 0 && prev.Items[0].Need == "fix" && !prev.Items[0].Flaky {
			prev.Resolved = true
		}
	}
	j := s.state.Jobs[h.Origin]
	if j == nil {
		j = newJob(by, h.Origin)
		s.state.Jobs[h.Origin] = j
	}
	if j.Handoff != nil && (j.By != by || j.Handoff.Key != h.Key) {
		return nil, kit.Errorf("repair_owned", "该落地已经有人接手")
	}
	j.By = by
	j.Handoff = &h
	if err := s.locate(map[string]*job{h.Origin: j}); err != nil {
		return nil, err
	}
	dirs := map[string]bool{}
	if j.Target.Dir != "" && j.Target.Reason == "" {
		dirs[j.Target.Dir] = true
	}
	if j.TellDir != nil {
		dirs[*j.TellDir] = true
	}
	if j.Card != nil {
		c, err := s.readCard(*j.Card)
		if err != nil {
			return nil, err
		}
		if c.Dir != "" {
			dirs[c.Dir] = true
		}
	}
	s.located = j
	j.Resolved = false
	j.Abandoned = false
	result["dirs"] = slices.Sorted(maps.Keys(dirs))
	return result, nil
}

// 复查可能排队，也可能等待正在报问题的测试让出位置。等待时放锁。
// 回来只在同一份记录上继续，期间另有交接或新报告就由新一轮接着做。
var errChanged = errors.New("复查期间跟进状态已更新")

func (s *service) recheck(source string, data []byte, answer any) error {
	// 本轮前面已送出的待办也要在放锁前保存，下一份报告才能撤回。
	if err := s.save(); err != nil {
		return err
	}
	s.lock.Unlock()
	s.lock = nil
	result := invoke(s.git.CommonDir, data, answer, source, "fix-recheck")
	var err error
	s.lock, err = kit.Lock(filepath.Join(s.root, "state.lock"))
	if err != nil {
		return err
	}
	current, err := os.ReadFile(filepath.Join(s.root, "state.json"))
	if err != nil {
		s.lock.Unlock()
		s.lock = nil
		return err
	}
	if !bytes.Equal(current, s.persisted) {
		return errChanged
	}
	return result
}

func (s *service) verify(j *job, candidate string) (string, error) {
	if j.Abandoned {
		return "abandoned", nil
	}
	if j.Resolved {
		return "fixed", nil
	}
	source := j.Source
	req := reply{"version": 1, "main": s.main, "origin": j.Origin, "checks": j.Checks, "assigned": j.Address != "", "checked": j.Checked}
	if candidate != "" {
		req["candidate"] = candidate
	}
	if h := j.Handoff; h != nil {
		active, err := s.active(h)
		if err != nil || !active {
			return "moved", err
		}
		source = j.By
		req["key"] = h.Key
	} else {
		req["key"] = j.Items[0].Key
		req["flaky"] = j.Items[0].Flaky
	}
	cfg, err := s.git.Config("aigit-fix.recheck." + source)
	if err != nil {
		return "", err
	}
	if cfg == nil || *cfg != "v1" {
		return "", kit.Errorf("protocol", "%s 未登记复查 v1", source)
	}
	data, err := json.Marshal(req)
	if err != nil {
		return "", err
	}
	var answer struct {
		State     string         `json:"state"`
		Candidate string         `json:"candidate" kit:"optional"`
		Also      string         `json:"also" kit:"optional"`
		Checked   jsontext.Value `json:"checked" kit:"optional"`
	}
	if err = s.recheck(source, data, &answer); err != nil {
		return "unverified", err
	}
	if !s.current() {
		return "moved", nil
	}
	if answer.Checked != nil {
		j.Checked = answer.Checked
	}
	if answer.Also != "" {
		j.Other = answer.Also
	}
	if answer.State == "gone" {
		return "fixed", nil
	}
	if answer.State != "present" {
		return "unverified", nil
	}
	if h := j.Handoff; h != nil {
		if candidate != "" {
			return "handed_off", nil
		}
		if h.Verifying {
			return "verifying", nil
		}
	}
	if candidate == "" {
		return "broken", nil
	}
	if answer.Candidate == "gone" {
		return "ready", nil
	}
	return "unverified", nil
}

func (s *service) guard(id, base, candidate string) (reply, error) {
	j := s.state.Jobs[id]
	if j == nil {
		return nil, kit.Errorf("repair_unknown", "找不到修复 %s", id)
	}
	state := "moved"
	if base == "" || s.main == base {
		var err error
		state, err = s.verify(j, candidate)
		if err == errChanged {
			state = "moved"
		} else if err != nil {
			state = "unverified"
		}
	}
	result := reply{"state": state, "main": s.main, "handoff": j.Handoff, "model": nil, "effort": nil}
	if len(s.fixer) == 3 {
		result["model"] = s.fixer[1]
		result["effort"] = s.fixer[2]
	}
	return result, nil
}
