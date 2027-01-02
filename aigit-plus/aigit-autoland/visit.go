package main

import (
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"path/filepath"
)

// 一次补丁可能同时改到同仓库的几个工作目录。访客只占写入期间，
// 不替目标目录的会话收尾。目标目录的主流程仍按自己的事件落地。
func (w *work) visit(t tool) error {
	if t.Writes == nil {
		return nil
	}
	groups := map[string][]string{}
	for _, name := range *t.Writes {
		if !filepath.IsAbs(name) {
			continue
		}
		g, err := kit.DiscoverWorktree(filepath.Dir(name))
		if err != nil || g.CommonDir != w.Repo || g.WorkTree == "" || g.WorkTree == w.Dir {
			continue
		}
		rel, err := filepath.Rel(g.WorkTree, name)
		if err != nil {
			return err
		}
		groups[g.WorkTree] = append(groups[g.WorkTree], rel)
	}
	for dir, paths := range groups {
		e := w.event
		e.Dir = dir
		v, err := load(w.peer, e)
		if err != nil {
			return err
		}
		if v.LastID == e.ID {
			continue
		}
		key := w.key("visit", value(t.Call))
		if w.Type == "tool.start" {
			if err := v.start(key, job{Hold: "foreground"}, false); err != nil {
				return err
			}
		} else {
			v.close(key)
			// 没记成的留给那个目录自己收尾时再记，不耽误这边。
			if snap, err := publish(dir, w.writer(), paths, v.Release, false); err != nil {
				v.Fault = kit.AsError(err)
			} else {
				v.Release, v.Fault = nil, nil
				if err := v.recorded(snap, paths); err != nil {
					return err
				}
				v.observe(snap)
			}
		}
		v.LastID = e.ID
		if err := v.save(); err != nil {
			return err
		}
	}
	return nil
}
