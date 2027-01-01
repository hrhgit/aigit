package multi

import (
	"bufio"
	"encoding/json/v2"
	"fmt"
	"io"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const NotifyProtocol = 3

type Selection struct {
	Branch    string  `json:"branch"`
	Candidate *string `json:"candidate"`
	Machines  bool    `json:"machines"`
	Facts     bool    `json:"facts"`
	Drafts    bool    `json:"drafts"`
}

type Subscribe struct {
	Protocol uint8             `json:"protocol"`
	Want     Selection         `json:"want"`
	Have     map[string]string `json:"have"`
}

type RefChange struct {
	Old *string `json:"old"`
	New *string `json:"new"`
}

type Batch struct {
	Protocol  uint8                `json:"protocol"`
	Changes   map[string]RefChange `json:"changes"`
	PackBytes int                  `json:"pack_bytes"`
}

func (w Selection) includes(name string) bool {
	if head, ok := strings.CutPrefix(name, "refs/heads/"); ok && head != "" {
		return w.Branch == head || w.Candidate != nil && *w.Candidate == head
	}
	if Machine(name) != nil {
		return w.Machines || w.Facts
	}
	rest, ok := strings.CutPrefix(name, VersionPrefix)
	change, oid, _ := strings.Cut(rest, "/")
	return w.Drafts && ok && change != "" && oid != "" && !strings.Contains(oid, "/")
}

func (w Selection) roots() []string {
	roots := []string{"refs/heads/"}
	if w.Machines || w.Facts {
		roots = append(roots, MachinePrefix)
	}
	if w.Drafts {
		roots = append(roots, VersionPrefix)
	}
	return roots
}

func changes(before, after map[string]string) map[string]RefChange {
	out := map[string]RefChange{}
	for name, oid := range after {
		old, ok := before[name]
		if !ok {
			out[name] = RefChange{New: &oid}
		} else if oid != old {
			out[name] = RefChange{Old: &old, New: &oid}
		}
	}
	for name, oid := range before {
		if _, ok := after[name]; !ok {
			out[name] = RefChange{Old: &oid}
		}
	}
	return out
}

func pack(repo *kit.Git, known map[string]bool, delta map[string]RefChange) ([]byte, error) {
	tips := map[string]bool{}
	for _, change := range delta {
		if change.New != nil && !known[*change.New] {
			tips[*change.New] = true
		}
	}
	if len(tips) == 0 {
		return nil, nil
	}
	revisions := slices.Sorted(maps.Keys(tips))
	ids := slices.Sorted(maps.Keys(known))
	missing, err := repo.MissingCommits(ids)
	if err != nil {
		return nil, err
	}
	for _, id := range ids {
		if !missing[id] {
			revisions = append(revisions, "^"+id)
		}
	}
	return repo.Run([]byte(strings.Join(revisions, "\n")+"\n"), "pack-objects", "--stdout", "--revs", "--thin", "--delta-base-offset")
}

// 文件戳只决定何时再问 Git。目录换名重建时也要核对文件身份。
func stat(path string) kit.FileStamp {
	stamp, _ := kit.Stamp(path)
	return stamp
}

// RefWatch 监视引用目录、打包引用和 reftable 的文件戳，只用于决定要不要再问 Git。
type RefWatch struct {
	dir   string
	files map[string]kit.FileStamp
}

// NewRefWatch 登记 packed-refs、reftable 与指定引用根目录的初始文件戳。
func NewRefWatch(dir string, roots ...string) *RefWatch {
	w := &RefWatch{dir: filepath.Clean(dir), files: map[string]kit.FileStamp{}}
	for _, name := range append([]string{"packed-refs", "reftable/tables.list"}, roots...) {
		path := filepath.Join(w.dir, name)
		w.files[path] = stat(path)
	}
	return w
}

// AddParents 补充引用所在各级子目录的监视，覆盖带目录分隔的分支或版本引用。
func (w *RefWatch) AddParents(names ...string) {
	for _, name := range names {
		for parent := filepath.Dir(filepath.Join(w.dir, name)); parent != w.dir && parent != filepath.Dir(parent); parent = filepath.Dir(parent) {
			if _, ok := w.files[parent]; ok {
				break
			}
			w.files[parent] = stat(parent)
		}
	}
}

// Changed 核对并更新所有已登记路径的文件戳，有任意变化时返回 true。
func (w *RefWatch) Changed() bool {
	changed := false
	for path, before := range w.files {
		if after := stat(path); after != before {
			w.files[path] = after
			changed = true
		}
	}
	return changed
}

// Count 返回当前已监视的路径数，用于判断本轮是否新增了引用父目录。
func (w *RefWatch) Count() int { return len(w.files) }

func emitBatch(repo *kit.Git, out io.Writer, known map[string]bool, delta map[string]RefChange) error {
	data, err := pack(repo, known, delta)
	if err != nil {
		return err
	}
	line, err := json.Marshal(Batch{NotifyProtocol, delta, len(data)}, json.Deterministic(true))
	if err != nil {
		return err
	}
	if _, err = out.Write(append(line, '\n')); err != nil {
		return err
	}
	_, err = out.Write(data)
	return err
}

// Serve 只在对方收妥上一批后再发送，输入断开时退出。
func Serve(path string, in io.Reader, out io.Writer) error {
	repo, err := kit.DiscoverWorktree(path)
	if err != nil {
		return err
	}
	if _, err = fmt.Fprintf(out, "{\"protocol\":%d,\"event\":\"ready\"}\n", NotifyProtocol); err != nil {
		return err
	}
	reader := bufio.NewReader(in)
	line, err := reader.ReadBytes('\n')
	if err == io.EOF && len(line) == 0 {
		return nil
	}
	if err != nil && err != io.EOF {
		return err
	}
	var request Subscribe
	if err = kit.Decode(line, &request); err != nil {
		return err
	}
	if request.Protocol != NotifyProtocol {
		return kit.Errorf("notify_protocol", "订阅协议 %d 不受支持，需要 %d", request.Protocol, NotifyProtocol)
	}
	want, previous := request.Want, request.Have
	// 引用旧值只看上一批。已确认的对象属于这条连接，删掉引用也不必重传。
	known := map[string]bool{}
	for name, oid := range previous {
		if !want.includes(name) || !kit.ValidOID(oid) || len(oid) != 40 {
			return kit.Errorf("notify", "订阅基线无效")
		}
		known[oid] = true
	}
	closed, untilEOF, err := os.Pipe()
	if err != nil {
		return err
	}
	defer func() { _ = closed.Close() }()
	received := make(chan struct{})
	done := make(chan struct{})
	defer close(done)
	go func() {
		defer func() { _ = untilEOF.Close() }()
		defer close(received)
		for {
			ack, err := reader.ReadBytes('\n')
			if len(ack) > 0 {
				select {
				case received <- struct{}{}:
				case <-done:
					return
				}
			}
			if err != nil {
				return
			}
		}
	}()
	roots := want.roots()
	files := NewRefWatch(repo.CommonDir, roots...)
	// 缺失多级目录时，中间一层在登记期间出现也要重新选取监听位置。
	files.AddParents(roots...)
	files.AddParents("reftable/tables.list")
	files.AddParents(Branch(want.Branch))
	if want.Candidate != nil {
		files.AddParents(Branch(*want.Candidate))
	}
	var scanned kit.FileStamp
	for first := true; ; first = false {
		if want.Drafts {
			if err := files.draftDirs(&scanned); err != nil {
				return err
			}
		}
		current, err := repo.ListRefs(roots...)
		if err != nil {
			return err
		}
		for name := range current {
			if !want.includes(name) {
				delete(current, name)
			}
		}
		if first || !maps.Equal(current, previous) {
			delta := changes(previous, current)
			if err = emitBatch(repo, out, known, delta); err != nil {
				return err
			}
			if _, ok := <-received; !ok {
				return nil
			}
			for _, change := range delta {
				if change.New != nil {
					known[*change.New] = true
				}
			}
			previous = current
		}
		if !files.wait(closed, received) {
			return nil
		}
	}
}
