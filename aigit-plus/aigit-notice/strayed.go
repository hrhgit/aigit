package main

import (
	"fmt"
	"path/filepath"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// strayed 在会话从自己的工作目录改到主检出时告诉它。只认工具明确报出的路径，
// 命令写了哪些文件工具不说，这里也不猜。
func strayed(p *kit.Peer, e *event) error {
	if e.Type != "tool.end" {
		return nil
	}
	var t tool
	if err := kit.Decode(e.Data, &t); err != nil {
		return err
	}
	if t.Writes == nil || t.OK != nil && !*t.OK {
		return nil
	}
	var root string
	var paths []string
	for _, path := range *t.Writes {
		if !filepath.IsAbs(path) {
			continue // 在自己的目录里
		}
		at, err := mainCheckout(e, filepath.Dir(path))
		if err != nil {
			return err
		}
		if at == "" {
			continue
		}
		rel, err := filepath.Rel(at, path)
		if err != nil {
			return err
		}
		root, paths = at, append(paths, filepath.ToSlash(rel))
	}
	if len(paths) == 0 {
		return nil
	}
	const most = 8
	list := strings.Join(paths[:min(len(paths), most)], "、")
	if len(paths) > most {
		list += fmt.Sprintf(" 等 %d 个文件", len(paths))
	}
	say := kit.Say{
		To: e.Session, Actor: e.Actor, Need: "act", When: []any{"next"}, ID: "notice/main-checkout/" + e.ID,
		Text: "刚才写的 " + list + " 在主检出 " + root + "，不在你的工作目录 " + e.Dir + "。主检出里没提交的改动会挡住它跟上主干。改错了地方就挪回来。",
	}
	err := p.Say(e.Dir, say)
	if kit.IsCode(err, "no_actor") {
		say.Actor = nil // 子 agent 刚好结束了，交给会话
		err = p.Say(e.Dir, say)
	}
	return err
}

// mainCheckout 说 dir 是不是在本仓库的主检出里，是就给出它的根。会话自己就在主检出时不算。
func mainCheckout(e *event, dir string) (string, error) {
	g, err := kit.DiscoverLocal(dir)
	if kit.IsCode(err, "not_a_repo") {
		return "", nil
	}
	if err != nil {
		return "", err
	}
	if g.CommonDir != e.Repo || g.WorkTree == "" || g.WorkTree == e.Dir {
		return "", nil
	}
	branch := "main"
	configured, err := g.Config("aigit.main")
	if err != nil {
		return "", err
	}
	if configured != nil {
		branch = *configured
	}
	head, err := kit.Command(g.WorkTree, "git", "symbolic-ref", "--quiet", "HEAD").Output()
	if err != nil || strings.TrimSpace(string(head)) != "refs/heads/"+strings.TrimPrefix(branch, "refs/heads/") {
		return "", nil // 分离的 HEAD 不是主检出
	}
	return g.WorkTree, nil
}
