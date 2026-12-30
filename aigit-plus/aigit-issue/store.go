package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"time"
	"unicode"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const defaultDir = "docs/issues"

type repo struct {
	*kit.Git
	start, dir string
}
type broken struct {
	Path string `json:"path"`
	Why  string `json:"why"`
}
type found struct {
	issues []issue
	broken []broken
}

func open(start string) (*repo, error) {
	git, err := kit.Discover(start)
	if err != nil {
		return nil, err
	}
	r := &repo{Git: git, start: start, dir: defaultDir}
	folder, err := r.config("aigit-issue.dir")
	if err != nil {
		return nil, err
	}
	dir := defaultDir
	if folder != nil {
		dir = kit.NormalizeRelPath(*folder)
		if dir == "" {
			return nil, kit.Errorf("config", "aigit-issue.dir 要是仓库里的目录：%s", *folder)
		}
	}
	r.dir = dir
	return r, nil
}
func (r *repo) config(key string) (*string, error) {
	values, err := r.ConfigAll(key, false)
	if err != nil || len(values) == 0 {
		return nil, err
	}
	return &values[len(values)-1], nil
}
func (r *repo) folder() (string, error) {
	if r.WorkTree == "" {
		_, _, err := kit.GitOutput(r.start, "git rev-parse --show-toplevel", nil, "rev-parse", "--show-toplevel")
		return "", err
	}
	return filepath.Join(r.WorkTree, r.dir), nil
}
func isIssue(name string) bool {
	return strings.HasSuffix(name, ".md") && name[0] >= '0' && name[0] <= '9'
}
func (r *repo) read(main bool) (found, error) {
	var names []string
	var data [][]byte
	if main {
		head, err := r.ReadRef("refs/aigit/main")
		if err != nil {
			return found{}, err
		}
		if head == nil {
			return found{}, kit.Errorf("no_main", "没有主干 refs/aigit/main，先运行 aigit setup")
		}
		tree, err := r.Run(nil, "ls-tree", "-z", *head+":"+r.dir)
		if kit.IsCode(err, "git") {
			return found{}, nil
		}
		if err != nil {
			return found{}, err
		}
		var ids []string
		for row := range strings.SplitSeq(string(tree), "\x00") {
			info, name, ok := strings.Cut(row, "\t")
			fields := strings.Fields(info)
			if ok && len(fields) == 3 && fields[1] == "blob" && isIssue(name) {
				names = append(names, name)
				ids = append(ids, fields[2])
			}
		}
		data, err = r.Objects(ids)
		if err != nil {
			return found{}, err
		}
	} else {
		dir, err := r.folder()
		if err != nil {
			return found{}, err
		}
		entries, err := os.ReadDir(dir)
		if os.IsNotExist(err) {
			return found{}, nil
		}
		if err != nil {
			return found{}, err
		}
		for _, entry := range entries {
			if !isIssue(entry.Name()) || !entry.Type().IsRegular() {
				continue
			}
			bytes, err := os.ReadFile(filepath.Join(dir, entry.Name()))
			if err != nil {
				return found{}, err
			}
			names = append(names, entry.Name())
			data = append(data, bytes)
		}
	}
	var result found
	for n := len(names) - 1; n >= 0; n-- {
		file := names[n]
		path := r.dir + "/" + file
		i, why := parse(strings.TrimSuffix(file, ".md"), path, strings.ToValidUTF8(string(data[n]), "�"))
		if why != "" {
			result.broken = append(result.broken, broken{path, why})
		} else {
			result.issues = append(result.issues, i)
		}
	}
	return result, nil
}
func (f found) pick(name string) (issue, error) {
	name = strings.TrimSuffix(name[strings.LastIndexAny(name, "/\\")+1:], ".md")
	var hits []issue
	for _, i := range f.issues {
		if i.Name == name {
			return i, nil
		}
		if name != "" && strings.Contains(i.Name, name) {
			hits = append(hits, i)
		}
	}
	if len(hits) == 1 {
		return hits[0], nil
	}
	if len(hits) == 0 {
		return issue{}, kit.Errorf("not_found", "没有叫 %s 的问题", name)
	}
	var names []string
	for _, i := range hits {
		names = append(names, i.Name)
	}
	return issue{}, kit.Errorf("ambiguous", "%s 对得上几条，写全一点：%s", name, strings.Join(names, "、"))
}
func dateOf(seconds int64) string { return time.Unix(seconds, 0).UTC().Format("2006-01-02") }
func (r *repo) seenNow(version *string) (string, string, error) {
	env := []string{"GIT_COMMITTER_DATE=", "GIT_COMMITTER_NAME=aigit", "GIT_COMMITTER_EMAIL=aigit"}
	out, err := kit.GitAt(r.start, "git var GIT_COMMITTER_IDENT", env, nil, "var", "GIT_COMMITTER_IDENT")
	if err != nil {
		return "", "", err
	}
	fields := strings.Fields(string(out))
	zone, _ := strconv.ParseInt(fields[len(fields)-1], 10, 64)
	today := dateOf(time.Now().Unix() + zone/100*3600 + zone%100*60)
	machine, err := r.config("aigit.machineName")
	if err != nil {
		return "", "", err
	}
	if machine == nil {
		name, err := os.Hostname()
		if err != nil {
			name = "未命名机器"
		}
		machine = &name
	}
	at := "还没有提交"
	if version != nil {
		at = *version
	} else if head, _, err := kit.GitOutput(r.start, "git rev-parse", nil, "rev-parse", "--verify", "-q", "HEAD"); err == nil {
		at = strings.TrimSpace(string(head))
		at = at[:min(8, len(at))]
	}
	return today, fmt.Sprintf("%s %s %s", today, *machine, at), nil
}
func (r *repo) report(i issue, full bool) string {
	version := func(name string) string {
		cmd := exec.Command(name, "--version")
		cmd.Dir = r.start
		out, err := cmd.Output()
		if err != nil {
			return "未知"
		}
		return strings.TrimSpace(string(out))
	}
	exe := os.Getenv("AIGIT_EXE")
	if exe == "" {
		exe = "aigit"
	}
	osName := runtime.GOOS
	if osName == "darwin" {
		osName = "macos"
	}
	arch := runtime.GOARCH
	if arch == "amd64" {
		arch = "x86_64"
	} else if arch == "arm64" {
		arch = "aarch64"
	}
	if !full {
		i.Title = strip(i.Title)
		i.Body = strip(i.Body)
	}
	return fmt.Sprintf("# %s\n\n%s\n\n**环境：** %s，%s，%s %s\n", i.Title, i.Body, version(exe), version("git"), osName, arch)
}
func strip(text string) string {
	var result []string
	code := false
	for line := range strings.Lines(text) {
		line = strings.TrimSuffix(line, "\n")
		if strings.HasPrefix(strings.TrimSpace(line), "```") {
			if !code {
				result = append(result, "（代码已略去）")
			}
			code = !code
		} else if !code {
			result = append(result, hidePaths(line))
		}
	}
	return strings.Join(result, "\n")
}
func hidePaths(line string) string {
	var result strings.Builder
	start := 0
	add := func(word string) {
		drive := len(word) > 2 && word[1] == ':' && strings.ContainsAny(word[2:3], "/\\") && strings.ContainsRune("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ", rune(word[0]))
		if drive || strings.HasPrefix(word, "~/") || strings.HasPrefix(word, "\\\\") || strings.HasPrefix(word, "/") && strings.Contains(word[1:], "/") {
			word = "<路径>"
		}
		result.WriteString(word)
	}
	for pos, c := range line {
		if unicode.IsSpace(c) || strings.ContainsRune("`\"'()（），。；、<>|", c) {
			add(line[start:pos])
			result.WriteRune(c)
			start = pos + len(string(c))
		}
	}
	add(line[start:])
	return result.String()
}
