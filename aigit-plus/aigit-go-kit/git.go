package kit

import (
	"bytes"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
)

// Git 是一个仓库：公共目录（各工作目录共用）和当前的工作目录。
type Git struct {
	CommonDir string
	GitDir    string
	// WorkTree 是工作目录的根，在 .git 里或裸仓库时是空的。
	WorkTree string
}

// DataDir 是 aigit 的数据目录。
func (g *Git) DataDir() string { return filepath.Join(g.CommonDir, "aigit") }

func gitCommand(dir string, args []string, env ...string) *exec.Cmd {
	cmd := exec.Command("git", append([]string{"-c", "core.quotePath=false"}, args...)...)
	cmd.Dir = dir
	cmd.Env = cleanEnv(append(env, "GIT_TERMINAL_PROMPT=0", "GIT_NO_REPLACE_OBJECTS=1")...)
	return cmd
}

// Discover 从 start 找仓库。
func Discover(start string) (*Git, error) {
	return discoverLocal(start, false)
}

// DiscoverCommon 供只用公共目录的短命令使用。底座在公共目录调用，
// status 通常在工作目录根调用。这两处按 Git 的布局直接定位，其他情形交给 Git。
func DiscoverCommon(start string) (*Git, error) {
	root, err := filepath.Abs(start)
	if err != nil {
		return Discover(start)
	}
	root = realPath(root)
	gitDir := filepath.Join(root, ".git")
	info, err := os.Lstat(gitDir)
	switch {
	case os.IsNotExist(err):
		gitDir, root = root, ""
	case err != nil:
		return Discover(start)
	case info.Mode().IsRegular():
		path, err := os.ReadFile(gitDir)
		value, ok := strings.CutPrefix(string(path), "gitdir: ")
		if err != nil || !ok {
			return Discover(start)
		}
		gitDir = gitPath(root, value)
	case !info.IsDir():
		return Discover(start)
	}
	common := gitDir
	if path, err := os.ReadFile(filepath.Join(gitDir, "commondir")); err == nil {
		common = gitPath(gitDir, string(path))
	} else if !os.IsNotExist(err) {
		return Discover(start)
	}
	head, err := os.Stat(filepath.Join(gitDir, "HEAD"))
	if err != nil || !head.Mode().IsRegular() || !isDir(filepath.Join(common, "objects")) || !isDir(filepath.Join(common, "refs")) {
		return Discover(start)
	}
	return &Git{CommonDir: common, GitDir: gitDir, WorkTree: root}, nil
}

func gitPath(base, value string) string {
	return realPath(joinGitPath(base, value))
}

func joinGitPath(base, value string) string {
	path := strings.TrimRight(value, "\r\n")
	if !filepath.IsAbs(path) {
		path = filepath.Join(base, path)
	}
	return path
}

// DiscoverWorktree 也接受工作目录内的文件，和 Rust 插件的目录查找一致。
func DiscoverWorktree(start string) (*Git, error) {
	return discoverLocal(start, true)
}

func discover(start string, allowFile bool) (*Git, error) {
	dir := start
	if allowFile {
		if info, err := os.Stat(start); err == nil && !info.IsDir() {
			dir = filepath.Dir(start)
		}
	}
	ask := func(what ...string) (output, []string, error) {
		args := append([]string{"rev-parse", "--path-format=absolute"}, what...)
		out, err := run(gitCommand(dir, args), nil)
		return out, strings.Split(out.text(), "\n"), err
	}
	out, lines, err := ask("--git-common-dir", "--git-dir", "--show-toplevel")
	if err == nil && out.code != 0 {
		out, lines, err = ask("--git-common-dir", "--git-dir") // 裸仓库或在 .git 里，没有工作目录
	}
	if err != nil {
		return nil, Errorf("git", "无法启动 git：%v", SystemError(err))
	}
	if out.code != 0 {
		if allowFile && outsideRepo(dir) {
			return nil, Errorf("not_a_repo", "%s 不在 git 仓库里", start)
		}
		return nil, Errorf("not_a_repo", "%s 不在 git 仓库里：%s", start, out.stderr)
	}
	if len(lines) < 2 {
		return nil, Errorf("git", "git rev-parse 没有给出仓库目录")
	}
	g := &Git{CommonDir: realPath(lines[0]), GitDir: realPath(lines[1])}
	if len(lines) > 2 {
		g.WorkTree = realPath(lines[2])
	}
	return g, nil
}

// 只有确实找不到仓库时才省去 Git 的诊断，保留损坏仓库的详细错误。
func outsideRepo(dir string) bool {
	path, err := filepath.Abs(dir)
	if err != nil {
		return false
	}
	for {
		for _, name := range []string{".git", "HEAD"} {
			if _, err := os.Lstat(filepath.Join(path, name)); !errors.Is(err, os.ErrNotExist) {
				return false
			}
		}
		parent := filepath.Dir(path)
		if parent == path {
			return true
		}
		path = parent
	}
}

func realPath(path string) string {
	path = filepath.FromSlash(strings.TrimRight(path, "\r"))
	if real, err := filepath.EvalSymlinks(path); err == nil {
		return real
	}
	return path
}

func (g *Git) run(input []byte, args ...string) (output, error) {
	out, err := run(gitCommand(g.CommonDir, args, "GIT_DIR="+g.CommonDir), input)
	if err != nil {
		return out, Errorf("git", "无法启动 git：%v", err)
	}
	return out, nil
}

// Run 跑一条 git，失败就报错。
func (g *Git) Run(input []byte, args ...string) ([]byte, error) {
	out, err := g.run(input, args...)
	if err != nil {
		return nil, err
	}
	if out.code != 0 {
		return nil, Errorf("git", "git %s 失败：%s", strings.Join(args, " "), out.stderr)
	}
	return out.stdout, nil
}

// ReadRef 读一个引用指向的对象号，没有这个引用时是 nil。
func (g *Git) ReadRef(name string) (*string, error) {
	return g.optional("读引用 "+name, "rev-parse", "--verify", "--quiet", name)
}

// Config 读一项配置，没设或设成空的是 nil。
func (g *Git) Config(key string) (*string, error) {
	if entries, ok := g.configValues(key, false); ok {
		if len(entries) == 0 {
			return nil, nil
		}
		value := strings.TrimRight(entries[len(entries)-1].Value, " \t\r\n")
		if value == "" {
			return nil, nil
		}
		return &value, nil
	}
	return g.optional("读配置 "+key, "config", "--get", key)
}

// optional 跑一条用退出码 1 表示“没有”的查询。
func (g *Git) optional(what string, args ...string) (*string, error) {
	out, err := g.run(nil, args...)
	if err != nil {
		return nil, err
	}
	text := out.text()
	switch {
	case out.code == 1 || out.code == 0 && text == "":
		return nil, nil
	case out.code != 0:
		return nil, Errorf("git", "%s 失败：%s", what, out.stderr)
	default:
		return &text, nil
	}
}

// SetConfig 写本仓库的配置。
func (g *Git) SetConfig(key, value string) error {
	_, err := g.Run(nil, "config", "--local", "--replace-all", key, value)
	return err
}

// Managed 说归仓库的设置是不是由主干上的 .aigit/config 统一管理。是的话写在本机不生效。
func (g *Git) Managed() (bool, error) {
	main, err := g.ReadRef(mainRef)
	if err != nil || main == nil {
		return false, err
	}
	found, err := g.Run(nil, "ls-tree", "--name-only", *main, "--", ".aigit/config")
	return len(bytes.TrimSpace(found)) > 0, err
}

var oid = regexp.MustCompile(`^(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})$`)

// ValidOID 看是不是完整的对象号。
func ValidOID(text string) bool { return oid.MatchString(text) }

// WriteBlob 存一份内容，给出对象号。
func (g *Git) WriteBlob(data []byte) (string, error) {
	out, err := g.Run(data, "hash-object", "-w", "--stdin")
	return strings.TrimSpace(string(out)), err
}

// Objects 一次读一批完整对象号的内容，按问的次序给出，没有的是 nil。
func (g *Git) Objects(ids []string) ([][]byte, error) {
	if len(ids) == 0 {
		return nil, nil
	}
	for _, id := range ids {
		if !ValidOID(id) {
			return nil, Errorf("git", "对象号无效：%s", id)
		}
	}
	return g.ObjectSpecs(ids)
}

// ObjectSpecs 也接受 <提交>:<路径>，一行对应一个对象。
func (g *Git) ObjectSpecs(ids []string) ([][]byte, error) {
	if len(ids) == 0 {
		return nil, nil
	}
	fixed := true
	for _, spec := range ids {
		id, path, _ := strings.Cut(spec, ":")
		if !ValidOID(id) || strings.HasPrefix(path, "./") || strings.HasPrefix(path, "../") || strings.ContainsRune(path, 0) {
			fixed = false
		}
		if strings.ContainsAny(spec, "\n\r") {
			return nil, Errorf("git", "对象名无效：%s", spec)
		}
	}
	if fixed {
		return g.fixedObjects(ids)
	}
	rest, err := g.Run([]byte(strings.Join(ids, "\n")+"\n"), "cat-file", "--batch")
	if err != nil {
		return nil, err
	}
	return ParseObjects(rest, len(ids))
}

// ParseObjects 解读批量对象。收件钩子在 Git 临时对象目录下自行执行 cat-file。
func ParseObjects(rest []byte, count int) ([][]byte, error) {
	broken := Errorf("git", "git cat-file --batch 的输出读不懂")
	objects := make([][]byte, 0, count)
	for range count {
		head, after, found := bytes.Cut(rest, []byte("\n"))
		if !found {
			return nil, broken
		}
		words := strings.Fields(string(head))
		if len(words) == 2 && words[1] == "missing" {
			objects, rest = append(objects, nil), after
			continue
		}
		if len(words) != 3 {
			return nil, broken
		}
		size, err := strconv.Atoi(words[2])
		if err != nil || size < 0 || len(after) < size+1 {
			return nil, broken
		}
		objects, rest = append(objects, after[:size:size]), after[size+1:]
	}
	return objects, nil
}

// isDir 看是不是已有的目录。
func isDir(path string) bool {
	info, err := os.Stat(path)
	return err == nil && info.IsDir()
}

// GitOutput 在工作目录里运行 git，保留退出码 1（如配置没有匹配项）。
func GitOutput(dir, what string, input []byte, args ...string) ([]byte, int, error) {
	out, err := run(gitCommand(dir, args), input)
	if err != nil {
		return nil, -1, Errorf("git", "无法启动 git：%v", SystemError(err))
	}
	if out.code != 0 && (out.code != 1 || args[0] != "config") {
		return nil, out.code, Errorf("git", "%s 失败：%s", what, out.stderr)
	}
	return out.stdout, out.code, nil
}
