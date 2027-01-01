package main

import (
	"crypto/sha256"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (j *job) isNotice() bool {
	if j.Handoff != nil || len(j.Items) == 0 {
		return false
	}
	it := j.Items[0]
	return it.Need != "fix" && (it.About.Change != "" || it.About.Dir != "" && it.Anchor == "")
}

// 外呼和等目录锁时都放开总锁，回来只认还在当前报告里的结果。
func (s *service) outside(call func() error) error {
	s.lock.Unlock()
	s.lock = nil
	callErr := call()
	var err error
	s.lock, err = kit.Lock(filepath.Join(s.root, "state.lock"))
	if err != nil {
		return err
	}
	if err = s.load(); err != nil {
		return err
	}
	return callErr
}

type destination struct {
	source, dir string
	seq         uint64
}

func (s *service) deliverNotices(source string, notices map[string]*job) error {
	dirs := map[destination][]string{}
	pending := map[destination]bool{}
	for id, j := range notices {
		if !j.Resolved {
			t := j.Target
			it := j.Items[0]
			switch {
			case t.Reason == "dir_remote":
				j.State = "elsewhere"
				j.Reason = ""
				continue
			case t.Reason != "":
				j.stuck(t.Reason)
				continue
			case j.State == "told" && j.TellDir != nil && *j.TellDir == t.Dir && j.SentLevel >= it.Level:
				d := destination{j.Source, *j.TellDir, s.state.Seq[j.Source]}
				dirs[d] = append(dirs[d], id)
				continue
			}
			// 先记下可能已经送到的键，进程中断后下一次仍能撤掉。
			if j.TellDir != nil && *j.TellDir != t.Dir {
				old := *j
				old.Resolved = true
				s.state.Jobs[id+"@"+*old.TellDir] = &old
				d := destination{j.Source, *old.TellDir, s.state.Seq[j.Source]}
				pending[d] = true
				dirs[d] = append(dirs[d], id+"@"+*old.TellDir)
			}
			j.TellDir = &t.Dir
			j.SentKey = it.Key
			j.State = "waiting"
			j.Reason = ""
		}
		if j.TellDir == nil {
			delete(s.state.Jobs, id)
			continue
		}
		d := destination{j.Source, *j.TellDir, s.state.Seq[j.Source]}
		pending[d] = true
		dirs[d] = append(dirs[d], id)
	}
	if err := s.save(); err != nil {
		return err
	}
	if s.recovery == "scan" {
		if err := s.findOrphans(source, dirs); err != nil {
			return err
		}
	}
	var busy []destination
	for d := range dirs {
		if !pending[d] && s.recovery != "scan" {
			continue
		}
		done, err := s.tryDir(d, dirs[d], false)
		if err != nil {
			return err
		}
		if !done {
			busy = append(busy, d)
		}
	}
	for _, d := range busy {
		if _, err := s.tryDir(d, dirs[d], true); err != nil {
			return err
		}
	}
	return nil
}

func (s *service) tryDir(d destination, ids []string, wait bool) (bool, error) {
	path := filepath.Join(s.root, "tell-locks", fmt.Sprintf("%x.lock", sha256.Sum256([]byte(kit.DirKey(d.dir)))))
	var lock *kit.FileLock
	var err error
	if wait {
		err = s.outside(func() error {
			var e error
			lock, e = kit.Lock(path)
			return e
		})
	} else {
		lock, err = kit.TryLock(path)
	}
	if lock != nil {
		defer lock.Unlock()
	}
	if err != nil || lock == nil {
		return false, err
	}
	for _, clear := range []bool{false, true} {
		if s.state.Seq[d.source] != d.seq || !s.current() {
			break
		}
		batch, single := s.plan(ids, clear)
		if len(batch) > 0 {
			if err = s.sendNotices(d, path, batch, clear); err != nil {
				return false, err
			}
		}
		for _, entry := range single {
			if s.state.Seq[d.source] != d.seq || !s.current() {
				break
			}
			if err = s.sendNotices(d, path, []noticeCall{entry}, clear); err != nil {
				return false, err
			}
		}
	}
	return true, s.save()
}

type noticeCall struct {
	id string
	it item
}

func (s *service) plan(ids []string, clear bool) (batch, single []noticeCall) {
	live := map[string]bool{}
	failed := map[string]bool{}
	var candidates []noticeCall
	for _, id := range ids {
		j := s.state.Jobs[id]
		if j == nil || j.ReplayClear {
			continue
		}
		it := j.Items[0]
		if !j.Resolved {
			live[it.Key] = true
			if j.State != "told" {
				for _, p := range it.Paths {
					failed[p] = true
				}
			}
		}
		if j.Resolved == clear && (clear || j.State == "waiting" && j.Main == s.main) {
			candidates = append(candidates, noticeCall{id, it})
		}
	}
	for _, c := range candidates {
		if clear && live[c.it.Key] {
			delete(s.state.Jobs, c.id)
			continue
		}
		if clear && slices.ContainsFunc(c.it.Paths, func(p string) bool { return failed[p] }) {
			continue
		}
		if c.it.Level > 0 {
			single = append(single, c)
		} else {
			batch = append(batch, c)
		}
	}
	slices.SortFunc(batch, func(a, b noticeCall) int {
		if n := slices.Compare(a.it.Paths, b.it.Paths); n != 0 {
			return n
		}
		return strings.Compare(a.it.Key, b.it.Key)
	})
	return
}

func (s *service) sendNotices(d destination, path string, calls []noticeCall, clear bool) error {
	var results []string
	err := s.outside(func() error {
		if _, err := os.Stat(d.dir); clear && os.IsNotExist(err) {
			results = make([]string, len(calls))
			return nil
		}
		results = sendBatch(d.dir, path, calls, clear)
		return nil
	})
	if err != nil || s.state.Seq[d.source] != d.seq {
		return err
	}
	for i, c := range calls {
		j := s.state.Jobs[c.id]
		if j == nil {
			continue
		}
		switch {
		case results[i] != "" && clear:
			j.stuck("clear_failed")
		case results[i] != "":
			j.stuck(results[i])
		case clear && s.recovery == "replay":
			// 来源尚未提交重放结果。若又收到重放，幂等重做本轮撤回。
			j.ReplayClear = true
		case clear:
			delete(s.state.Jobs, c.id)
		default:
			j.State = "told"
			j.Reason = ""
			j.SentLevel = c.it.Level
		}
	}
	return s.save()
}

// 来源隔离损坏的记录后，从收件箱找回可能遗漏的旧键。
func (s *service) findOrphans(source string, dirs map[destination][]string) error {
	type key struct {
		Dir string `json:"dir" kit:"optional"`
		Key string `json:"key" kit:"optional"`
	}
	var status struct {
		Held []key `json:"held" kit:"optional"`
		Dirs []struct {
			Dir  string `json:"dir"`
			Held []key  `json:"held" kit:"optional"`
		} `json:"dirs" kit:"optional"`
	}
	seq := s.state.Seq[source]
	if err := s.outside(func() error {
		err := kit.Aigit(s.git.CommonDir, &status, "agent", "status", "--summary", "--json")
		if err != nil && kit.AsError(err).Code != "plugin_not_found" {
			return err
		}
		return nil
	}); err != nil {
		return err
	}
	if s.state.Seq[source] != seq {
		return nil
	}
	for _, v := range status.Dirs {
		for _, k := range v.Held {
			if k.Dir == "" {
				k.Dir = v.Dir
			}
			status.Held = append(status.Held, k)
		}
	}
	known := map[key]bool{}
	for _, j := range s.state.Jobs {
		if j.Source == source && j.TellDir != nil {
			known[key{*j.TellDir, j.SentKey}] = true
		}
	}
	for _, k := range status.Held {
		if known[k] || k.Dir == "" || !strings.HasPrefix(k.Key, "aigit-"+source+":") {
			continue
		}
		j := newJob(source, "")
		j.Resolved = true
		j.TellDir = &k.Dir
		j.SentKey = k.Key
		j.Items = []item{{Key: k.Key, About: about{Dir: k.Dir}, Need: "know"}}
		s.state.Jobs[source+":"+k.Key+"@"+k.Dir] = j
		d := destination{source, k.Dir, seq}
		dirs[d] = append(dirs[d], source+":"+k.Key+"@"+k.Dir)
		known[k] = true
	}
	return s.save()
}
