package main

import (
	"encoding/hex"
	"fmt"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const name = "files"

var points = []kit.Point{kit.Status}

func main() {
	app := kit.Start("aigit-files", "aigit files [install|uninstall|settings|status]", "列出被忽略的文件类别并报告私密文件")
	defer app.Recover()
	command := app.Subcommand(map[string]string{
		"install":   "登记到 aigit.status",
		"uninstall": "撤掉 aigit.status 登记",
		"settings":  "列出可以设置的项（供 aigit settings 调用）",
		"status":    "检查各工作目录是否有私密文件可能进版本",
	})
	if command == "settings" {
		app.SaySettings(kit.Enabled(name, true, "私密文件可能进版本时报警"))
		return
	}
	dir, err := app.Dir()
	if err != nil {
		app.Fail(err)
	}
	git, err := kit.DiscoverWorktree(dir)
	if err != nil {
		app.Fail(err)
	}
	switch command {
	case "install", "uninstall":
		install := command == "install"
		result, err := git.SetPoints(name, points, install)
		if err != nil {
			app.Fail(err)
		}
		text := "已撤掉私密文件报警登记"
		if install {
			text = "已登记私密文件报警"
		}
		app.Say(map[string]any{"ok": true, "installed": result.Installed, "changed": result.Changed}, text)
	case "status":
		if err := status(app, git); err != nil {
			app.Fail(err)
		}
	default:
		if err := list(app, git); err != nil {
			app.Fail(err)
		}
	}
}

func list(app *kit.App, git *kit.Git) error {
	dir := git.WorkTree
	if dir == "" {
		return kit.Errorf("not_a_worktree", "请在 Git 工作目录中运行 aigit files")
	}
	private, err := readRules(dir, privateFile)
	if err != nil {
		return err
	}
	cache, err := readRules(dir, cacheFile)
	if err != nil {
		return err
	}
	var m matcher
	defer m.close()
	items, err := scan(git, &m, private, cache)
	if err != nil {
		return err
	}
	exposed, err := exposures(dir, &m, private)
	if err != nil {
		return err
	}
	result := directory(dir)
	result["ok"], result["items"], result["exposed"] = true, items, exposed
	app.Say(result, render(items, exposed))
	return nil
}

func display(raw string) (string, string) {
	if utf8.ValidString(raw) {
		return raw, ""
	}
	original := hex.EncodeToString([]byte(raw))
	var text strings.Builder
	for len(raw) > 0 {
		r, n := utf8.DecodeRuneInString(raw)
		if r == utf8.RuneError && n == 1 {
			// Rust 将一段截断的 UTF-8 前缀显示成一个替换字符。
			for n < len(raw) && !utf8.FullRuneInString(raw[:n]) && raw[n]&0xc0 == 0x80 {
				n++
			}
		}
		text.WriteRune(r)
		raw = raw[n:]
	}
	return text.String(), original
}

func directory(dir string) map[string]any {
	text, raw := display(dir)
	result := map[string]any{"dir": text}
	if raw != "" {
		result["dir_raw"] = raw
	}
	return result
}

type label struct {
	Path string `json:"path"`
	Raw  string `json:"path_raw,omitzero"`
}

func pathLabel(path string) label {
	text, raw := display(path)
	return label{text, raw}
}

func (l label) text() string {
	if l.Raw != "" {
		return fmt.Sprintf("%q（原始字节 %s）", l.Path, l.Raw)
	}
	if strings.IndexFunc(l.Path, unicode.IsControl) >= 0 {
		return strconv.Quote(l.Path)
	}
	return l.Path
}

func records(data []byte) []string {
	var out []string
	for path := range strings.SplitSeq(string(data), "\x00") {
		if path != "" {
			out = append(out, path)
		}
	}
	return out
}

func lsFiles(dir string, args ...string) ([]string, error) {
	data, _, err := kit.GitOutput(dir, "git -C "+dir+" ls-files "+strings.Join(args, " "), nil, append([]string{"ls-files", "-z"}, args...)...)
	return records(data), err
}
