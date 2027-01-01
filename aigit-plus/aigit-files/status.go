package main

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type exposure struct {
	label
	Tracked bool `json:"tracked"`
}

func exposures(dir string, m *matcher, private string) ([]exposure, error) {
	if kit.EmptyFileRules(private) {
		return nil, nil
	}
	paths, err := lsFiles(dir, "--cached", "--others", "--exclude-standard")
	if err != nil {
		return nil, err
	}
	hits, err := m.Matches(private, paths)
	if err != nil {
		return nil, err
	}
	var found []string
	for i, hit := range hits {
		if hit {
			found = append(found, paths[i])
		}
	}
	if len(found) == 0 {
		return nil, nil
	}
	slices.Sort(found)
	found = slices.Compact(found)
	index, err := lsFiles(dir, "--cached")
	if err != nil {
		return nil, err
	}
	tracked := map[string]bool{}
	for _, path := range index {
		tracked[path] = true
	}
	out := make([]exposure, len(found))
	for i, path := range found {
		out[i] = exposure{pathLabel(path), tracked[path]}
	}
	return out, nil
}

const examples = 5

func warning(hits []exposure) string {
	var paths []string
	var tracked, loose bool
	for i, hit := range hits {
		state := "未忽略"
		if hit.Tracked {
			tracked = true
			state = "已跟踪"
		} else {
			loose = true
		}
		if i < examples {
			paths = append(paths, hit.text()+"（"+state+"）")
		}
	}
	more := ""
	if len(hits) > examples {
		more = " 等"
	}
	text := fmt.Sprintf("%d 个私密文件可能进版本：%s%s。", len(hits), strings.Join(paths, "、"), more)
	if loose {
		text += " 尚未忽略的，请加进 .gitignore。"
	}
	if tracked {
		text += " 已被跟踪的，请用 git rm --cached 取消跟踪，再加进 .gitignore。Git 历史里还留着旧内容。"
	}
	return text
}

func check(git *kit.Git, dir string, main bool, m *matcher) ([]exposure, error) {
	if _, err := os.Stat(dir); err != nil {
		if !main && os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	if !main {
		if _, err := os.Stat(filepath.Join(dir, ".git")); err != nil {
			return nil, err
		}
		other, err := kit.DiscoverLocal(dir)
		if err != nil {
			return nil, err
		}
		if other.WorkTree == "" || other.CommonDir != git.CommonDir {
			return nil, kit.Errorf("repo", "%s 的 Git 工作目录无法与中心对应", dir)
		}
		id, err := os.ReadFile(filepath.Join(other.GitDir, "aigit-dir-id"))
		if os.IsNotExist(err) {
			return nil, nil
		}
		if err != nil {
			return nil, err
		}
		if !utf8.Valid(id) {
			return nil, kit.Errorf("io", "stream did not contain valid UTF-8")
		}
		if strings.TrimSpace(string(id)) == "" {
			return nil, kit.Errorf("config", "接入标记 aigit-dir-id 为空")
		}
	}
	private, err := readRules(dir, privateFile)
	if err != nil {
		return nil, err
	}
	return exposures(dir, m, private)
}

func status(app *kit.App, git *kit.Git) error {
	reg, err := git.CheckPoints(name, points, "aigit files install")
	if err != nil {
		return err
	}
	data, err := git.Run(nil, "worktree", "list", "--porcelain", "-z")
	if err != nil {
		return err
	}
	var m matcher
	defer m.Close()
	since := time.Now().Unix()
	var alarms []map[string]any
	lines := []string{reg.Text()}
	for i, record := range strings.Split(string(data), "\x00\x00") {
		fields := strings.Split(record, "\x00")
		dir, ok := strings.CutPrefix(fields[0], "worktree ")
		if !ok || slices.Contains(fields, "bare") {
			continue
		}
		hits, err := check(git, dir, i == 0, &m)
		if err == nil && len(hits) == 0 {
			continue
		}
		alarm := directory(dir)
		alarm["since"] = since
		var text string
		if err != nil {
			e := kit.AsError(kit.SystemError(err))
			text = "无法检查私密文件：" + e.Message
			alarm["kind"], alarm["error"] = "files_check_failed", e.Code
		} else {
			text = warning(hits)
			alarm["kind"], alarm["total"], alarm["exposed"] = "private_exposed", len(hits), hits[:min(examples, len(hits))]
		}
		alarm["text"] = text
		alarms = append(alarms, alarm)
		lines = append(lines, fmt.Sprintf("%s  %s", alarm["dir"], text))
	}
	if len(alarms) == 0 {
		lines = append(lines, "没有发现可能进版本的私密文件。")
	}
	app.Say(map[string]any{"ok": true, "installed": reg.Complete, "registration": reg, "alarms": alarms, "held": []any{}}, strings.Join(lines, "\n"))
	return nil
}
