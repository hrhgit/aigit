package main

import (
	"encoding/json/jsontext"
	"fmt"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type statusReply struct {
	DirID  *string `json:"dir_id"`
	Branch *string `json:"branch"`
	Mirror *struct {
		Branch *string `json:"branch"`
	} `json:"mirror"`
	Unfinished bool             `json:"unfinished_write"`
	Merging    *string          `json:"merging"`
	Following  *string          `json:"following"`
	Unresolved []jsontext.Value `json:"unresolved"`
	Pending    []jsontext.Value `json:"pending"`
	Status     *struct {
		Conflicts []jsontext.Value `json:"conflicts"`
		Queue     *struct {
			Kind  string `json:"kind"`
			State string `json:"state"`
		} `json:"queue"`
		Version *struct {
			Commit string `json:"commit"`
			Who    *struct {
				Agent *string `json:"agent"`
			} `json:"who"`
		} `json:"version"`
	} `json:"status"`
}

func (s *statusReply) conflicted() bool {
	return len(s.Pending) > 0 || s.Status != nil && len(s.Status.Conflicts) > 0
}
func (s *statusReply) idle() error {
	if s.Unfinished || s.Merging != nil || s.Following != nil || len(s.Unresolved) > 0 {
		return kit.Errorf("merging", "先用 aigit merge 或 aigit sync 处理尚未完成的并入")
	}
	return nil
}
func (r *repo) workStatus() (*statusReply, error) {
	var s statusReply
	err := kit.Aigit(r.root, &s, "status", "--no-plugins", "--json")
	return &s, err
}

type work struct {
	*repo
	temp, hold, base, head, tree string
	session                      *string
	conflicted                   bool
}

func (r *repo) hold(key string, seconds int) error {
	args := []string{"hold", "--release", key, "--json"}
	if seconds > 0 {
		args = []string{"hold", key, "--for", fmt.Sprint(seconds), "--json"}
	}
	return kit.Aigit(r.root, &struct{}{}, args...)
}
func (r *repo) openWork() (*work, error) {
	temp, err := os.MkdirTemp("", "aigit-line-")
	if err != nil {
		return nil, err
	}
	w := &work{repo: r, temp: temp, hold: filepath.Base(temp)}
	if err := r.hold(w.hold, 3600); err != nil {
		_ = os.RemoveAll(temp)
		return nil, err
	}
	if err := w.publish(); err != nil {
		_ = r.hold(w.hold, 0)
		_ = os.RemoveAll(temp)
		return nil, err
	}
	return w, nil
}
func (w *work) close() {
	if err := w.repo.hold(w.hold, 0); err != nil {
		e := kit.AsError(err)
		kit.Log(kit.LevelWarn, e.Code, "aigit-line: "+e.Message)
	}
	_ = os.RemoveAll(w.temp)
}
func (w *work) publish() error {
	s, err := w.workStatus()
	if err != nil {
		return err
	}
	if err := s.idle(); err != nil {
		return err
	}
	var published struct {
		statusReply
		Base      string  `json:"base"`
		Head      string  `json:"head"`
		Carried   *string `json:"carried_version"`
		Published *string `json:"published"`
	}
	if err := kit.Aigit(w.root, &published, "publish", "--json"); err != nil {
		return err
	}
	w.base, w.head = published.Base, published.Head
	base, err := w.repo.tree(w.base)
	if err != nil {
		return err
	}
	recorded := base
	if published.Carried != nil {
		recorded, err = w.repo.tree(*published.Carried)
		if err != nil {
			return err
		}
	}
	if _, err := w.index("current", nil, "read-tree", recorded); err != nil {
		return err
	}
	observed, err := w.refresh()
	if err != nil {
		return err
	}
	if observed != recorded && (published.Published != nil || observed != base) {
		return kit.Errorf("changed", "工作目录在发布快照后发生变化，请重试")
	}
	others, err := w.index("current", nil, "ls-files", "--others", "--exclude-standard", "-z")
	if err != nil {
		return err
	}
	if len(others) != 0 {
		return kit.Errorf("changed", "工作目录在发布快照后出现未记录文件，请重试")
	}
	w.tree = observed
	w.conflicted = published.conflicted()
	if agent := os.Getenv("AIGIT_AGENT"); agent != "" {
		w.session = &agent
	} else if observed == recorded && published.Carried != nil && published.Status != nil {
		v := published.Status.Version
		if v != nil && v.Commit == *published.Carried && v.Who != nil {
			w.session = v.Who.Agent
		}
	}
	return nil
}

// 所有索引操作都用临时文件，调用者的暂存区和钩子不参与。
func (w *work) index(name string, input []byte, args ...string) ([]byte, error) {
	env := []string{"GIT_INDEX_FILE=" + filepath.Join(w.temp, name)}
	config := []string{"-c", "core.sparseCheckout=false", "-c", "index.sparse=false", "-c", "core.hooksPath=" + w.temp}
	data, _, err := w.WorkGit(w.root, "git "+args[0], env, input, append(config, args...)...)
	return data, err
}
func (w *work) refresh() (string, error) {
	if _, err := w.index("current", nil, "add", "-u", "--", "."); err != nil {
		return "", err
	}
	data, err := w.index("current", nil, "write-tree")
	return strings.TrimSpace(string(data)), err
}

type edit struct{ mode, oid string }
type delta map[string]edit

func (w *work) diff(target, scope string) (delta, error) {
	args := []string{"diff-tree", "--no-commit-id", "--raw", "--no-abbrev", "--no-renames", "-r", "-z", w.tree, target, "--"}
	if scope != "" {
		args = append(args, scope)
	}
	data, _, err := w.WorkGit(w.root, "比较目录快照", []string{"GIT_LITERAL_PATHSPECS=1"}, nil, args...)
	if err != nil {
		return nil, err
	}
	fields := strings.Split(string(data), "\x00")
	changes := delta{}
	for n := 0; n < len(fields) && fields[n] != ""; n += 2 {
		info := strings.Split(fields[n], " ")
		if len(info) != 5 {
			return nil, kit.Errorf("git", "无法读取 Git 快照差异")
		}
		if n+1 >= len(fields) {
			return nil, kit.Errorf("git", "Git 快照差异缺少路径")
		}
		path := fields[n+1]
		if info[0] == ":160000" || info[1] == "160000" {
			return nil, kit.Errorf("submodule", "请单独处理子模块 %s", display(path))
		}
		changes[path] = edit{info[1], info[3]}
	}
	return changes, nil
}
func display(path string) string { return strings.ToValidUTF8(path, "�") }
func (d delta) edits(paths []string) []byte {
	var buf strings.Builder
	// 先删后加，允许文件与目录互换。
	for _, deleted := range []bool{true, false} {
		for _, path := range paths {
			e := d[path]
			if (e.mode == "000000") == deleted {
				fmt.Fprintf(&buf, "%s %s\t%s\x00", e.mode, e.oid, path)
			}
		}
	}
	return []byte(buf.String())
}
func (d delta) collisions(paths []string, raw []byte) []string {
	var found []string
	for file := range strings.SplitSeq(string(raw), "\x00") {
		if file == "" {
			continue
		}
		file = strings.TrimSuffix(file, "/")
		_, hit := d[file]
		for n, c := range file {
			if c == '/' {
				if _, ok := d[file[:n]]; ok {
					hit = true
					break
				}
			}
		}
		prefix := file + "/"
		n, _ := slices.BinarySearch(paths, prefix)
		if hit || n < len(paths) && strings.HasPrefix(paths[n], prefix) {
			found = append(found, display(file))
		}
	}
	return found
}
func (w *work) apply(target, scope string) ([]string, error) {
	changes, err := w.diff(target, scope)
	if err != nil || len(changes) == 0 {
		return nil, err
	}
	paths := slices.Sorted(maps.Keys(changes))
	if _, err := w.index("desired", nil, "read-tree", w.tree); err != nil {
		return nil, err
	}
	if _, err := w.index("desired", changes.edits(paths), "update-index", "-z", "--index-info"); err != nil {
		return nil, err
	}
	data, err := w.index("desired", nil, "write-tree")
	if err != nil {
		return nil, err
	}
	target = strings.TrimSpace(string(data))
	if scope != "" {
		// update-index 可能隐式删掉挡在上层的文件，复核合成后的完整差异。
		composed, err := w.diff(target, "")
		if err != nil {
			return nil, err
		}
		var outside []string
		for _, path := range slices.Sorted(maps.Keys(composed)) {
			if _, ok := changes[path]; !ok {
				outside = append(outside, display(path))
			}
		}
		if len(outside) > 0 {
			return nil, failure("outside_scope", "目标位置的父路径在指定目录之外，未写入", outside)
		}
	}
	observed, err := w.refresh()
	if err != nil {
		return nil, err
	}
	if observed == w.tree {
		head, _, err := w.WorkGit(w.root, "复核工作目录 HEAD", nil, nil, "rev-parse", "--verify", "HEAD")
		if err != nil {
			return nil, err
		}
		if strings.TrimSpace(string(head)) != w.head {
			observed = ""
		}
	}
	if observed != w.tree {
		return nil, kit.Errorf("changed", "工作目录的文件已变化，未写入，请重试")
	}
	others, err := w.index("current", nil, "ls-files", "--others", "-z")
	if err != nil {
		return nil, err
	}
	if occupied := changes.collisions(paths, others); len(occupied) > 0 {
		return nil, failure("occupied", "目标位置有未纳入版本的文件，未写入", occupied)
	}
	if _, err := w.index("current", nil, "read-tree", "--no-sparse-checkout", "--no-recurse-submodules", "-m", "-u", w.tree, target); err != nil {
		return nil, err
	}
	for i, path := range paths {
		paths[i] = display(path)
	}
	return paths, nil
}
