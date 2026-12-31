package main

import (
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 排队只比较名字：同名的一次只给一条命令。这里只认命令会写哪个目录，不认它做什么。

func buildDir(path string) string { return "build:" + kit.DirKey(path) }
func workDir(path string) string  { return "worktree:" + kit.DirKey(path) }
func named(name string) string    { return "needs:" + name }

// place 是命令从哪里启动。git 是空的时候不在仓库里。
type place struct {
	dir string
	git *kit.Git
}

func placeOf(dir string) place {
	dir = kit.DirKey(dir)
	git, err := kit.DiscoverLocal(dir)
	if err != nil {
		git = nil
	}
	return place{dir, git}
}

func (p place) root() string {
	if p.git != nil && p.git.WorkTree != "" {
		return p.git.WorkTree
	}
	return p.dir
}

// writes 给出命令要独占的目录，没有就是空的。
func (p place) writes(argv []string) string {
	switch {
	case isCargo(argv):
		return p.cargoDir(argv, p.root())
	case fillsWorktree(argv):
		return workDir(p.root())
	}
	return ""
}

// scriptWrites 用于插件经 shell 跑的命令。只有一条命令时照它的参数算，看不懂的脚本
// 按环境和默认目录占住编译目录。
func (p place) scriptWrites(script string) string {
	argv := literalArgs(script)
	if fillsWorktree(argv) {
		return workDir(p.dir)
	}
	if !isCargo(argv) {
		argv = nil
	}
	return p.cargoDir(argv, p.dir)
}

func (p place) cargoDir(argv []string, root string) string {
	target, given := targetArg(argv)
	if !given {
		target, given = os.LookupEnv("CARGO_TARGET_DIR")
	}
	switch {
	case !given:
		return buildDir(filepath.Join(root, "target"))
	case filepath.IsAbs(target):
		return buildDir(target)
	}
	return buildDir(filepath.Join(p.dir, target))
}

// shellScript 给出 sh -c 后面的脚本。
func shellScript(argv []string) (string, bool) {
	if len(argv) >= 3 && argv[1] == "-c" && slices.Contains([]string{"sh", "bash"}, program(argv[0])) {
		return argv[2], true
	}
	return "", false
}

// literalArgs 只拆参数全是字面量的单条命令。有展开、管道或组合命令时给不出来。
func literalArgs(script string) []string {
	var args []string
	var word strings.Builder
	started := false
	quote := rune(0)
	chars := []rune(script)
	for i := 0; i < len(chars); i++ {
		ch := chars[i]
		switch {
		case quote == 0 && (ch == ' ' || ch == '\t'):
			if started {
				args = append(args, word.String())
				word.Reset()
				started = false
			}
			continue
		case quote == 0 && (ch == '\'' || ch == '"'):
			quote = ch
		case quote != 0 && ch == quote:
			quote = 0
		case quote == '\'':
			word.WriteRune(ch)
		case ch == '$' || ch == '`':
			return nil
		case quote == 0 && strings.ContainsRune("\n|&;()<>*?[#~{}", ch):
			return nil
		case ch == '\\':
			i++
			if i == len(chars) || chars[i] == '\n' {
				return nil
			}
			if quote != 0 && !strings.ContainsRune("\"\\$`", chars[i]) {
				word.WriteRune('\\')
			}
			word.WriteRune(chars[i])
		default:
			word.WriteRune(ch)
		}
		started = true
	}
	if quote != 0 {
		return nil
	}
	if started {
		args = append(args, word.String())
	}
	return args
}

func program(arg string) string { return strings.TrimSuffix(filepath.Base(arg), ".exe") }

func fillsWorktree(argv []string) bool {
	if len(argv) == 0 {
		return false
	}
	switch program(argv[0]) {
	case "make", "ninja", "pytest":
		return true
	case "go", "lake", "npm", "pnpm", "yarn":
		return len(argv) > 1 && slices.Contains([]string{"build", "test", "run", "check"}, argv[1])
	}
	return false
}

var cargoCommands = []string{
	"build", "b", "check", "c", "test", "t", "clippy", "bench", "run", "r",
	"doc", "rustc", "rustdoc", "nextest", "clean",
}

func isCargo(argv []string) bool {
	if len(argv) == 0 {
		return false
	}
	switch program(argv[0]) {
	case "cargo-nextest":
		return len(argv) > 2 && argv[1] == "nextest" && argv[2] == "run"
	case "cargo":
		return slices.ContainsFunc(own(argv[1:]), func(arg string) bool { return slices.Contains(cargoCommands, arg) })
	}
	return false
}

// own 是 -- 之前的参数，后面的归 cargo 启动的程序。
func own(args []string) []string {
	if i := slices.Index(args, "--"); i >= 0 {
		return args[:i]
	}
	return args
}

func targetArg(argv []string) (string, bool) {
	args := own(argv)
	for i, arg := range args {
		if arg == "--target-dir" && i+1 < len(args) {
			return args[i+1], true
		}
		if path, ok := strings.CutPrefix(arg, "--target-dir="); ok {
			return path, true
		}
	}
	return "", false
}
