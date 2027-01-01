package kit

import (
	"bytes"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"unicode"
)

func ReadFileRules(dir, name string) (string, error) {
	path := filepath.Join(dir, name)
	info, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		return "", nil
	}
	if err == nil && !info.Mode().IsRegular() {
		return "", Errorf("config", "声明 %s 不是普通文件", path)
	}
	if err == nil {
		var data []byte
		data, err = os.ReadFile(path)
		if err == nil {
			return string(data), nil
		}
	}
	return "", Errorf("config", "读声明 %s 失败：%v", path, SystemError(err))
}

func EmptyFileRules(rules string) bool {
	for line := range strings.SplitSeq(strings.TrimPrefix(rules, "\xef\xbb\xbf"), "\n") {
		line = strings.TrimSuffix(line, "\r")
		if !strings.HasPrefix(line, "#") && !strings.HasPrefix(line, "!") && strings.Trim(line, " ") != "" {
			return false
		}
	}
	return true
}

// 同一轮只建一个空仓库，隔离项目、全局和系统的忽略规则。
type FileMatcher struct{ root string }

func (m *FileMatcher) Close() {
	if m.root != "" {
		_ = os.RemoveAll(m.root)
	}
}

func (m *FileMatcher) git(args ...string) *exec.Cmd {
	cmd := exec.Command("git", args...)
	cmd.Dir = m.root
	cmd.Env = slices.DeleteFunc(os.Environ(), func(pair string) bool {
		key, _, _ := strings.Cut(pair, "=")
		return strings.HasPrefix(key, "GIT_")
	})
	cmd.Env = append(cmd.Env, "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL="+filepath.Join(m.root, "empty-config"))
	return cmd
}

func (m *FileMatcher) init() error {
	if m.root != "" {
		return nil
	}
	root, err := os.MkdirTemp("", "aigit-files-")
	if err != nil {
		return err
	}
	m.root = root
	if err := os.Mkdir(filepath.Join(root, "work"), 0700); err != nil {
		return err
	}
	if out, err := m.git("init", "--quiet", "--bare", "--template=", "repo").CombinedOutput(); err != nil {
		return Errorf("git", "初始化文件分类的临时仓库 失败：%s", bytes.TrimSpace(out))
	}
	return nil
}

func (m *FileMatcher) Matches(rules string, paths []string) ([]bool, error) {
	hits := make([]bool, len(paths))
	if len(paths) == 0 || EmptyFileRules(rules) {
		return hits, nil
	}
	if err := m.init(); err != nil {
		return nil, err
	}
	if err := os.WriteFile(filepath.Join(m.root, "rules"), []byte(rules), 0600); err != nil {
		return nil, err
	}
	var input strings.Builder
	for _, path := range paths {
		if strings.HasPrefix(path, ":") {
			input.WriteString("./")
		}
		input.WriteString(path)
		input.WriteByte(0)
	}
	// check-ignore 每条都刷新输出，直接用文件，避免大批路径在管道里反复唤醒。
	in, err := os.CreateTemp(m.root, "in-")
	if err != nil {
		return nil, err
	}
	defer func() { _ = in.Close() }()
	out, err := os.CreateTemp(m.root, "out-")
	if err != nil {
		return nil, err
	}
	defer func() { _ = out.Close() }()
	if _, err = in.WriteString(input.String()); err != nil {
		return nil, err
	}
	if _, err = in.Seek(0, 0); err != nil {
		return nil, err
	}
	cmd := m.git("--git-dir=../repo", "--work-tree=.", "-c", "core.excludesFile=../rules", "check-ignore", "--no-index", "-z", "--stdin", "-v", "-n")
	cmd.Dir = filepath.Join(m.root, "work")
	var stderr bytes.Buffer
	cmd.Stdin, cmd.Stdout, cmd.Stderr = in, out, &stderr
	if err := cmd.Run(); err != nil && (cmd.ProcessState == nil || cmd.ProcessState.ExitCode() != 1) {
		return nil, Errorf("git", "匹配文件分类规则（git check-ignore） 失败：%s", bytes.TrimSpace(stderr.Bytes()))
	}
	data, err := os.ReadFile(out.Name())
	if err != nil {
		return nil, err
	}
	fields := strings.Split(string(data), "\x00")
	invalid := Errorf("git", "git check-ignore 返回了不完整或不同序的路径")
	if len(fields) != len(paths)*4+1 || fields[len(fields)-1] != "" {
		return nil, invalid
	}
	for i, path := range paths {
		pattern, echo := fields[4*i+2], fields[4*i+3]
		if echo != path && !(strings.HasPrefix(path, ":") && echo == "./"+path) {
			return nil, invalid
		}
		hits[i] = pattern != "" && !strings.HasPrefix(pattern, "!")
	}
	return hits, nil
}

const KeepKey = "aigit-keep.dir"

func KeepDir(value string) (string, error) {
	dir := strings.Trim(value, "/")
	if dir == "" || strings.ContainsAny(dir, "\\*?[]:") || strings.IndexFunc(dir, unicode.IsControl) >= 0 {
		return "", Errorf("config", "留底目录须为仓库内的字面路径")
	}
	for part := range strings.SplitSeq(dir, "/") {
		if part == "" || part == "." || part == ".." || strings.EqualFold(part, ".git") {
			return "", Errorf("config", "留底目录须为仓库内的字面路径")
		}
	}
	return "/" + dir + "/", nil
}

func (g *Git) KeepDirs() ([]string, error) {
	values, err := g.ConfigAll(KeepKey, true)
	if err != nil {
		return nil, err
	}
	for _, value := range values {
		if dir, err := KeepDir(value); err != nil || dir != value {
			return nil, Errorf("config", "留底配置须以 / 开头和结尾")
		}
	}
	return values, nil
}
