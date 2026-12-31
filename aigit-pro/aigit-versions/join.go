package main

import (
	"encoding/json/jsontext"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

type version struct {
	Commit string `json:"commit"`
	Change string `json:"change"`
	Tree   string `json:"tree"`
	Base   string `json:"base"`
}

type draft struct {
	ID     string           `json:"id"`
	State  string           `json:"state"`
	Landed bool             `json:"latest_landed"`
	Dir    *multi.CenterDir `json:"dir"`
	Latest *version         `json:"latest" kit:"nullable"`
}

func source(dir, id string) (*draft, error) {
	var answer struct {
		Changes []jsontext.Value `json:"changes"`
	}
	if err := kit.Request(dir, map[string]any{"op": "changes", "ids": []string{id}, "with": []string{"dir"}}, &answer); err != nil {
		return nil, err
	}
	var result struct {
		OK    bool    `json:"ok"`
		Error *string `json:"error"`
	}
	if len(answer.Changes) == 0 {
		return nil, kit.Errorf("not_found", "找不到唯一的改动 %s", id)
	}
	if err := kit.Decode(answer.Changes[0], &result); err != nil {
		return nil, err
	}
	if !result.OK {
		code := "not_found"
		if result.Error != nil {
			code = *result.Error
		}
		return nil, kit.Errorf(code, "找不到唯一的改动 %s", id)
	}
	var c draft
	if err := kit.Decode(answer.Changes[0], &c); err != nil {
		return nil, err
	}
	if c.State != "open" || c.Landed {
		return nil, kit.Errorf("closed", "这笔改动已关闭或已落地")
	}
	var main struct {
		Machine *string `json:"machine"`
	}
	if err := kit.Request(dir, map[string]any{"op": "main"}, &main); err != nil {
		return nil, err
	}
	if main.Machine == nil {
		return nil, kit.Errorf("machine", "缺少本机号")
	}
	if c.Dir.Owner(*main.Machine) == *main.Machine {
		return nil, kit.Errorf("local_change", "请指定已同步的外机草稿")
	}
	if c.Latest == nil {
		return nil, kit.Errorf("not_found", "没有收到草稿版本")
	}
	return &c, nil
}

func merge(dir string, req map[string]any) (string, error) {
	var reply struct {
		Conflicts []string `json:"conflicts"`
		Tree      *string  `json:"tree"`
	}
	req["op"] = "merge"
	if err := kit.Request(dir, req, &reply); err != nil {
		return "", err
	}
	if len(reply.Conflicts) > 0 {
		return "", kit.Errorf("conflict", "接续遇到冲突（%s）", strings.Join(reply.Conflicts, "、"))
	}
	if reply.Tree == nil {
		return "", kit.Errorf("merge", "缺少合并结果")
	}
	return *reply.Tree, nil
}

// 先把上次和本次草稿都放到目录的基线上，再比较两次差异。
func (v version) project(dir, base string) (string, error) {
	return merge(dir, map[string]any{"change": v.Change, "version": v.Commit, "base": v.Base, "tree": v.Tree, "theirs": base})
}

func (c *draft) previous(dir, stamp, base string) (string, error) {
	old, ok := strings.CutPrefix(stamp, *c.Dir.Machine+":")
	if !ok {
		return "", kit.Errorf("source_changed", "草稿来源机器已变化")
	}
	var history struct {
		Changes []struct {
			Versions []version `json:"versions" kit:"optional"`
		} `json:"changes"`
	}
	if err := kit.Request(dir, map[string]any{"op": "changes", "ids": []string{c.ID}, "with": []string{"versions"}}, &history); err != nil {
		return "", err
	}
	if len(history.Changes) > 0 {
		for _, v := range history.Changes[0].Versions {
			if v.Commit == old {
				return v.project(dir, base)
			}
		}
	}
	return "", kit.Errorf("not_found", "找不到上次接续的版本")
}

func apply(g *kit.Git, from, to string) error {
	patch, err := g.Run(nil, "diff", "--binary", "--full-index", "--no-ext-diff", "--no-textconv", "--no-renames", "--no-color", from, to, "--")
	if err != nil || len(patch) == 0 {
		return err
	}
	_, err = kit.GitAt(g.WorkTree, "git apply", nil, patch, "apply", "--whitespace=nowarn", "-")
	return err
}

type joined struct {
	OK      bool   `json:"ok"`
	Changed bool   `json:"changed"`
	Change  string `json:"change"`
	Version string `json:"version"`
	Source  struct {
		Machine string `json:"machine"`
		Change  string `json:"change"`
		Version string `json:"version"`
	} `json:"source"`
}

type published struct {
	Base    string  `json:"base"`
	Head    *string `json:"head"`
	Carried *string `json:"carried_version" kit:"nullable"`
	Status  *struct {
		Change *struct {
			ID string `json:"id"`
		} `json:"change"`
		Version *struct {
			Tree   string            `json:"tree"`
			Commit string            `json:"commit"`
			Labels map[string]string `json:"labels" kit:"optional"`
		} `json:"version"`
	} `json:"status" kit:"nullable"`
}

func join(g *kit.Git, id string) (*joined, error) {
	dir := g.WorkTree
	if dir == "" {
		return nil, kit.Errorf("not_a_worktree", "请在工作目录接续草稿")
	}
	lock, err := kit.Lock(filepath.Join(g.GitDir, "aigit-versions-join.lock"))
	if err != nil {
		return nil, err
	}
	defer lock.Unlock()
	c, err := source(dir, id)
	if err != nil {
		return nil, err
	}
	answer := &joined{OK: true}
	answer.Source.Change, answer.Source.Machine, answer.Source.Version = c.ID, *c.Dir.Machine, c.Latest.Commit
	key, stamp := "versions-join-"+c.ID, *c.Dir.Machine+":"+c.Latest.Commit
	var view published
	if err = kit.Aigit(dir, &view, "publish", "--json"); err != nil {
		return nil, err
	}
	var previous string
	var hasPrevious bool
	if view.Status != nil && view.Status.Version != nil {
		v := view.Status.Version
		previous, hasPrevious = v.Labels[key]
	}
	if previous == stamp {
		if view.Carried == nil || view.Status.Change == nil {
			return nil, kit.Errorf("publish", "没有取得目录版本")
		}
		answer.Change, answer.Version = view.Status.Change.ID, *view.Carried
		return answer, nil
	}
	ours := view.Carried
	if ours == nil {
		ours = view.Head
	}
	if ours == nil {
		return nil, kit.Errorf("publish", "没有取得目录版本")
	}
	incoming, err := c.Latest.project(dir, view.Base)
	if err != nil {
		return nil, err
	}
	common := view.Base
	if hasPrevious {
		common, err = c.previous(dir, previous, view.Base)
		if err != nil {
			return nil, err
		}
	}
	tree, err := merge(dir, map[string]any{"base": common, "tree": *ours, "theirs": incoming})
	if err != nil {
		return nil, err
	}
	baseTree, err := g.Run(nil, "rev-parse", "--verify", view.Base+"^{tree}")
	if err != nil {
		return nil, err
	}
	if strings.TrimSpace(string(baseTree)) == tree {
		return nil, kit.Errorf("empty", "接续结果与基线相同，没有可记下的草稿")
	}
	if err = apply(g, *ours, tree); err != nil {
		return nil, err
	}
	var saved published
	if err = kit.Aigit(dir, &saved, "publish", "--label", key+"="+stamp, "--json"); err != nil {
		return nil, err
	}
	if saved.Status == nil {
		return nil, kit.Errorf("changed", "目录在接续期间发生变化，请核对已记版本")
	}
	v := saved.Status.Version
	if v == nil || saved.Carried == nil || saved.Status.Change == nil || v.Tree != tree || v.Commit != *saved.Carried || v.Labels[key] != stamp {
		return nil, kit.Errorf("changed", "目录在接续期间发生变化，请核对已记版本")
	}
	answer.Changed, answer.Change, answer.Version = true, saved.Status.Change.ID, *saved.Carried
	return answer, nil
}
