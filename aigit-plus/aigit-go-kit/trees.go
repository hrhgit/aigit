package kit

import (
	"bufio"
	"bytes"
	"io"
	"os/exec"
	"strconv"
	"strings"
	"sync"
)

// 同一次命令按公共目录共享读取器。缺失的对象可能在下一次 fetch 到达，
// 引用也可能移动，两者都不能记住。
var objectReaders sync.Map // common dir -> *objectReader

// 和 Rust 共用库一样，每个对象库只限制批次结束后留下的数据。
const objectCacheBytes = 8 * 1024 * 1024

type objectReader struct {
	sync.Mutex
	cmd      *exec.Cmd
	in       io.WriteCloser
	out      *bufio.Reader
	bodies   map[string][]byte
	trees    map[string]string
	retained int
}

func (r *objectReader) resetCache() {
	r.bodies = make(map[string][]byte)
	r.trees = make(map[string]string)
	r.retained = 0
}

func (r *objectReader) rememberBody(name string, data []byte) {
	// 对象号可能从整份 Git 输出中切出，只保留名字本身。
	r.bodies[strings.Clone(name)] = data
	r.retained += len(name) + cap(data)
}

func (r *objectReader) rememberTree(name, tree string) {
	r.trees[strings.Clone(name)] = strings.Clone(tree)
	r.retained += len(name) + len(tree)
}

// 读完整批再换表。刚查的这一批能装下就留下，读取进程继续共用。
func (r *objectReader) finishBatch(names []string) {
	if r.retained <= objectCacheBytes {
		return
	}
	bodies, trees := r.bodies, r.trees
	r.resetCache()
	for _, name := range names {
		if data, ok := bodies[name]; ok {
			r.rememberBody(name, data)
			delete(bodies, name)
		}
		if tree, ok := trees[name]; ok {
			r.rememberTree(name, tree)
			delete(trees, name)
		}
		if r.retained > objectCacheBytes {
			r.resetCache()
			break
		}
	}
}

func (g *Git) reader() *objectReader {
	r, _ := objectReaders.LoadOrStore(g.CommonDir, &objectReader{})
	return r.(*objectReader)
}

func (r *objectReader) start(dir string) error {
	if r.cmd != nil {
		return nil
	}
	cmd := gitCommand(dir, []string{"cat-file", "--batch-command", "--buffer"}, "GIT_DIR="+dir)
	in, err := cmd.StdinPipe()
	if err != nil {
		return err
	}
	out, err := cmd.StdoutPipe()
	if err != nil {
		_ = in.Close()
		return err
	}
	if err := cmd.Start(); err != nil {
		return err
	}
	r.in, r.out, r.cmd = in, bufio.NewReader(out), cmd
	if r.bodies == nil {
		r.resetCache()
	}
	return nil
}

func (r *objectReader) stop() {
	if r.cmd != nil {
		_ = r.in.Close()
		_ = r.cmd.Wait()
		r.cmd = nil
	}
}

func closeObjectReaders() {
	objectReaders.Range(func(key, value any) bool {
		objectReaders.Delete(key)
		r := value.(*objectReader)
		r.Lock()
		r.stop()
		r.Unlock()
		return true
	})
}

type objectQuery int

const (
	objectBody objectQuery = iota
	objectTree
	commitBody
	commitInfo
)

// 一批只 flush 一次。Git 在读到 flush 以后才输出，管道两端不会互等。
func (r *objectReader) ask(dir string, names []string, query objectQuery, commits map[string][]byte) (err error) {
	if len(names) == 0 {
		return nil
	}
	if err = r.start(dir); err != nil {
		return err
	}
	defer func() {
		if err != nil {
			_ = r.cmd.Process.Kill()
			r.stop()
			err = Errorf("git", "git cat-file 失败：%v", err)
		}
	}()
	var input strings.Builder
	for _, name := range names {
		switch query {
		case objectTree:
			input.WriteString("info " + name + "^{tree}\n")
		case commitInfo:
			input.WriteString("info " + name + "\n")
		case objectBody, commitBody:
			input.WriteString("contents " + name + "\n")
		}
	}
	input.WriteString("flush\n")
	if _, err = io.WriteString(r.in, input.String()); err != nil {
		return err
	}
	for _, name := range names {
		head, err := r.out.ReadString('\n')
		if err != nil {
			return err
		}
		if strings.HasSuffix(head, " missing\n") {
			continue
		}
		fields := strings.Fields(head)
		if len(fields) != 3 || !ValidOID(fields[0]) {
			return Errorf("git", "无法解读对象头 %s", head)
		}
		if query == objectTree {
			r.rememberTree(name, fields[0])
			continue
		}
		if query == commitInfo {
			if fields[1] == "commit" {
				commits[name] = nil
			}
			continue
		}
		size, err := strconv.Atoi(fields[2])
		if err != nil || size < 0 {
			return Errorf("git", "无法解读对象长度 %s", head)
		}
		data := make([]byte, size)
		if _, err = io.ReadFull(r.out, data); err != nil {
			return err
		}
		if end, err := r.out.ReadByte(); err != nil || end != '\n' {
			return io.ErrUnexpectedEOF
		}
		if query == commitBody {
			if fields[1] == "commit" {
				commits[name] = data
			}
		} else {
			r.rememberBody(name, data)
		}
	}
	return nil
}

func (g *Git) fixedObjects(names []string) ([][]byte, error) {
	r := g.reader()
	r.Lock()
	defer r.Unlock()
	defer r.finishBatch(names)
	seen := map[string]bool{}
	var need []string
	for _, name := range names {
		if _, ok := r.bodies[name]; !ok && !seen[name] {
			seen[name] = true
			need = append(need, name)
		}
	}
	if err := r.ask(g.CommonDir, need, objectBody, nil); err != nil {
		return nil, err
	}
	result := make([][]byte, len(names))
	for i, name := range names {
		result[i] = bytes.Clone(r.bodies[name])
	}
	return result, nil
}

// ReadCommits 只返回实际存在的提交。只需确认类型时不读正文。
// 调用方按对象号去重，结果限本批使用，缺失项不跨批缓存。
func (g *Git) ReadCommits(ids []string, contents bool) (map[string][]byte, error) {
	for _, id := range ids {
		if !ValidOID(id) {
			return nil, Errorf("git", "对象号无效：%s", id)
		}
	}
	query := commitInfo
	if contents {
		query = commitBody
	}
	found := make(map[string][]byte, len(ids))
	r := g.reader()
	r.Lock()
	defer r.Unlock()
	if err := r.ask(g.CommonDir, ids, query, found); err != nil {
		return nil, err
	}
	return found, nil
}

// TreeReader 和 ObjectSpecs 共用进程，插件退出时一并关闭。
type TreeReader struct{ git *Git }

func (g *Git) OpenTrees() (*TreeReader, error) {
	r := g.reader()
	r.Lock()
	defer r.Unlock()
	if err := r.start(g.CommonDir); err != nil {
		return nil, err
	}
	return &TreeReader{g}, nil
}
func (t *TreeReader) Tree(commit string) (string, error) {
	if !ValidOID(commit) {
		return "", Errorf("git", "提交号无效：%s", commit)
	}
	r := t.git.reader()
	r.Lock()
	defer r.Unlock()
	if tree, ok := r.trees[commit]; ok {
		return tree, nil
	}
	defer r.finishBatch([]string{commit})
	if err := r.ask(t.git.CommonDir, []string{commit}, objectTree, nil); err != nil {
		return "", err
	}
	if tree, ok := r.trees[commit]; ok {
		return tree, nil
	}
	return "", Errorf("git", "无法读取 %s 的树：%s^{tree} missing", commit, commit)
}
func (t *TreeReader) Close() { t.git = nil }
