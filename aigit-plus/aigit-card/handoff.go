package main

import (
	"bytes"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"unicode/utf8"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (r repository) running(c *card) (bool, error) {
	return kit.LockBusy(filepath.Join(r.git.DataDir(), "dispatch", c.ID+".lock"))
}

func (r repository) requireDrafts(from, to string) error {
	var status struct {
		Installed *bool `json:"installed"`
		Drafts    *bool `json:"drafts"`
		Machines  []struct {
			ID     string `json:"machine"`
			Drafts *bool  `json:"drafts"`
		} `json:"machines" kit:"optional"`
	}
	if kit.Aigit(r.work, &status, "multi", "status", "--json") != nil || !kit.Says(status.Installed) {
		return kit.Errorf("no_drafts", "换机需要开启多机草稿同步，请先运行 aigit multi install <远端> --drafts")
	}
	me, err := machineID(r.work)
	if err != nil {
		return err
	}
	for i, id := range []string{from, to} {
		role := []string{"原执行", "目标"}[i]
		if id == me {
			if !kit.Says(status.Drafts) {
				return kit.Errorf("no_drafts", "%s机器未开启草稿同步，不能换机（请先用 aigit settings on aigit-multi.drafts 或 --drafts 开启）", role)
			}
		} else if !slices.ContainsFunc(status.Machines, func(m struct {
			ID     string `json:"machine"`
			Drafts *bool  `json:"drafts"`
		}) bool {
			return m.ID == id && kit.Says(m.Drafts)
		}) {
			return kit.Errorf("no_drafts", "%s机器 %s 未开启草稿同步，不能换机", role, short(id))
		}
	}
	return nil
}

func (r repository) objectsReady(c *card) error {
	if c.Dir != "" || c.Handoff == nil {
		return nil
	}
	main, err := r.main()
	if err != nil {
		return err
	}
	if !r.ancestor(c.Handoff.Base, main) {
		return kit.Errorf("handoff_waiting", "上一台机器的交接基线尚未同步到本机主干，等待同步完成")
	}
	if v := c.Handoff.Version; v != nil {
		commit, err := r.git.Commit(*v)
		if err != nil {
			return err
		}
		if commit == "" {
			return kit.Errorf("handoff_waiting", "上一台机器的交接版本尚未同步到本机，等待同步完成")
		}
	}
	return nil
}

type publication struct {
	Carried *string `json:"carried_version"`
	Base    *string `json:"base"`
	Main    *string `json:"main"`
	Head    *string `json:"head"`
	Status  *struct {
		Change *struct {
			ID string `json:"id"`
		} `json:"change"`
	} `json:"status"`
}

func publishDir(dir string, agent *string) (publication, error) {
	cmd := kit.Command(dir, "", "publish", "--json")
	cmd.Env = slices.DeleteFunc(cmd.Env, func(s string) bool { return strings.HasPrefix(s, "AIGIT_AGENT=") })
	if agent != nil {
		cmd.Env = append(cmd.Env, "AIGIT_AGENT="+*agent)
	}
	data, err := cmd.Output()
	var p publication
	if err != nil && len(data) == 0 {
		return p, kit.Errorf("aigit", "没能运行 aigit publish：%v", err)
	}
	err = kit.Checked(data, &p, "aigit publish")
	return p, err
}

func (r repository) draft(c *card) (string, *string, []string, error) {
	if c.Dir == "" {
		if h := c.Handoff; h != nil {
			return h.Base, h.Version, nil, nil
		}
		base, err := r.main()
		return base, nil, nil, err
	}
	view, err := publishDir(c.Dir, c.Agent)
	if err != nil {
		return "", nil, nil, err
	}
	if v := value(view.Carried); v != "" {
		base, err := r.gitText("show", "-s", "--format=%P", v)
		if err != nil {
			return "", nil, nil, err
		}
		if len(strings.Fields(base)) != 1 {
			return "", nil, nil, kit.Errorf("handoff", "交接版本 %s 的父提交数异常", v)
		}
		paths, err := r.diffNames(base, v)
		return base, &v, paths, err
	}
	base := value(first(view.Base, view.Main))
	if base == "" {
		base, err = r.main()
	}
	return base, nil, nil, err
}

func (r repository) pass(c *card, on string) error {
	if !c.here() || c.State == closed {
		return kit.Errorf("not_dispatched", "只能转交还在本机派工的卡")
	}
	if running, err := r.running(c); err != nil {
		return err
	} else if running {
		return kit.Errorf("running", "原执行者还在退出，稍后再试")
	}
	base, v, extra, err := r.draft(c)
	if err != nil {
		return err
	}
	for i, p := range extra {
		extra[i] = strings.ToValidUTF8(p, "�")
	}
	rec := record{
		Agent:           c.Agent,
		Result:          c.Result,
		Lessons:         c.Lessons,
		Left:            c.Left,
		Requests:        c.requests(),
		Actual:          sortedUnique(slices.Concat(c.actual, extra)),
		Landed:          c.landed,
		Pending:         c.pending,
		Delivery:        c.localDelivery,
		DeliveryUnknown: c.localDelivery == nil && c.Dir != "",
	}
	c.Handoff = &transfer{Base: base, Version: v, History: append(value(c.Handoff).History, rec)}
	c.PartsDone = c.deliveredParts()
	c.Generation++
	c.Append = nil
	c.On = &on
	c.Dir = ""
	c.Agent = nil
	c.Log = nil
	c.Execution = nil
	c.ResumeOnly = false
	c.resume(value(c.Order).Say)
	return nil
}

func mergeTree(dir, base, tree, theirs string) (string, error) {
	var reply struct {
		Tree      *string  `json:"tree"`
		Conflicts []string `json:"conflicts"`
	}
	if err := kit.Request(dir, object{"op": "merge", "base": base, "tree": tree, "theirs": theirs}, &reply); err != nil {
		return "", err
	}
	if len(reply.Conflicts) > 0 {
		return "", kit.Errorf("conflict", "接入交接版本时发生冲突：%s", strings.Join(reply.Conflicts, "、"))
	}
	if reply.Tree == nil {
		return "", kit.Errorf("merge", "内核合并回答缺少 tree")
	}
	return *reply.Tree, nil
}

func (r repository) applyTree(id, dir, from, to string) error {
	if from == to {
		return nil
	}
	index := filepath.Join(r.root, id+".handoff.index")
	defer func() { _ = os.Remove(index) }()
	run := func(args ...string) error {
		_, err := kit.GitAt(dir, "准备交接索引 "+id, []string{"GIT_INDEX_FILE=" + index}, nil, args...)
		return err
	}
	if err := run("read-tree", from); err != nil {
		return err
	}
	_ = run("update-index", "-q", "--refresh")
	if err := run("read-tree", "-m", "-u", from, to); err != nil {
		files, _ := r.diffNames(from, to)
		if len(files) == 0 {
			files = []string{"未知文件"}
		}
		return kit.Errorf("handoff_apply", "写入交接改动失败（%s）：%v", strings.Join(files, "、"), err)
	}
	return nil
}

func (r repository) verifyBlobs(dir, base, target string) ([]string, error) {
	if base == target {
		return nil, nil
	}
	out, err := r.git.Run(nil, "diff-tree", "-r", "--no-renames", "--raw", "-z", base, target)
	if err != nil {
		return nil, err
	}
	parts := bytes.Split(out, []byte{0})
	var bad, ids, paths, modes []string
	for i := 0; i+1 < len(parts); i += 2 {
		cols := strings.Fields(string(parts[i]))
		if len(cols) < 5 || !utf8.Valid(parts[i+1]) {
			continue
		}
		rel := string(parts[i+1])
		if cols[4] == "D" {
			if _, err := os.Lstat(filepath.Join(dir, rel)); !os.IsNotExist(err) {
				bad = append(bad, rel)
			}
		} else if slices.Contains([]string{"100644", "100755", "120000"}, cols[1]) {
			ids = append(ids, cols[3])
			paths = append(paths, rel)
			modes = append(modes, cols[1])
		}
	}
	blobs, err := r.git.Objects(ids)
	if err != nil {
		return nil, err
	}
	for i, rel := range paths {
		path := filepath.Join(dir, rel)
		var data []byte
		var err error
		if modes[i] == "120000" {
			var link string
			link, err = os.Readlink(path)
			data = []byte(link)
		} else {
			data, err = os.ReadFile(path)
		}
		if err != nil || blobs[i] == nil || !bytes.Equal(data, blobs[i]) {
			bad = append(bad, rel)
		}
	}
	return bad, nil
}

func (r repository) verifyTree(dir, base, target string) (publication, error) {
	saved, err := publishDir(dir, nil)
	if err != nil {
		return saved, err
	}
	actual := base
	if v := value(saved.Carried); v != "" {
		actual, err = r.tree(v)
		if err != nil {
			return saved, err
		}
	}
	var mismatch []string
	if actual != target {
		mismatch, err = r.diffNames(target, actual)
		if err != nil {
			return saved, err
		}
	}
	bad, err := r.verifyBlobs(dir, base, target)
	if err != nil {
		return saved, err
	}
	mismatch = sortedUnique(append(mismatch, bad...))
	if len(mismatch) > 0 {
		return saved, kit.Errorf("handoff_verify", "交接改动核对不一致：%s", strings.Join(mismatch, "、"))
	}
	return saved, nil
}

func (r repository) restore(c *card, dir string) (*receivedDraft, error) {
	tr := c.Handoff
	if tr == nil || c.Dir != "" {
		return nil, nil
	}
	if err := r.objectsReady(c); err != nil {
		return nil, err
	}
	view, err := publishDir(dir, nil)
	if err != nil {
		return nil, err
	}
	if view.Base == nil {
		return nil, kit.Errorf("publish", "接手目录缺少基线")
	}
	if !r.ancestor(tr.Base, *view.Base) {
		if _, err = command(dir, "sync"); err != nil {
			return nil, err
		}
		view, err = publishDir(dir, nil)
		if err != nil {
			return nil, err
		}
		if view.Base == nil {
			return nil, kit.Errorf("publish", "接手目录缺少基线")
		}
		if !r.ancestor(tr.Base, *view.Base) {
			return nil, kit.Errorf("handoff_verify", "接手目录未能跟上交接基线")
		}
	}
	if tr.Version == nil {
		return nil, nil
	}
	v := *tr.Version
	parents, err := r.gitText("show", "-s", "--format=%P", v)
	if err != nil {
		return nil, err
	}
	if parents != tr.Base {
		return nil, kit.Errorf("handoff", "交接版本 %s 的基线与交接记录 %s 不一致", v, tr.Base)
	}
	ours := first(view.Carried, view.Head)
	if ours == nil {
		return nil, kit.Errorf("publish", "没有取得接手目录版本")
	}
	oursTree, err := r.tree(*ours)
	if err != nil {
		return nil, err
	}
	baseTree, err := r.tree(*view.Base)
	if err != nil {
		return nil, err
	}
	target, err := r.tree(v)
	if err != nil {
		return nil, err
	}
	if tr.Base != *view.Base {
		target, err = mergeTree(dir, tr.Base, v, *view.Base)
		if err != nil {
			return nil, err
		}
	}
	if oursTree != baseTree && oursTree != target {
		target, err = mergeTree(dir, *view.Base, *ours, target)
		if err != nil {
			return nil, err
		}
	}
	if err = r.applyTree(c.ID, dir, oursTree, target); err != nil {
		return nil, err
	}
	recorded, err := r.verifyTree(dir, baseTree, target)
	if err != nil || target == baseTree {
		return nil, err
	}
	if oursTree == target && view.Carried != nil {
		recorded = view
	}
	if recorded.Status != nil && recorded.Status.Change != nil && recorded.Carried != nil {
		tree, err := r.tree(*recorded.Carried)
		if err != nil {
			return nil, err
		}
		if tree == target {
			return &receivedDraft{recorded.Status.Change.ID, *recorded.Carried}, nil
		}
	}
	return nil, kit.Errorf("handoff_verify", "接手目录记下的版本和核对过的文件不一致")
}
