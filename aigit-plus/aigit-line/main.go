package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type repo struct {
	*kit.Git
	root, start string
	app         *kit.App
}
type options struct {
	command, action, path, commit string
	limit, number                 uint64
	topic, message                *string
	only, land, none              bool
}
type pathFailure struct {
	error
	paths []string
}

func failure(code, message string, paths []string) error {
	return &pathFailure{kit.Errorf(code, "%s\n%s", message, strings.Join(paths, "\n")), paths}
}

var actions = map[string]string{
	"undo": "撤回一次改动，或只反做某个目录", "back": "将一个目录的内容退回到指定提交",
	"try": "暂存、切换和采用实验版本", "install": "登记实验状态", "uninstall": "撤掉实验状态登记",
	"status": "查看实验状态", "settings": "列出可以设置的项（供 aigit settings 调用）",
}
var trials = map[string]string{"start": "占住工作目录并保存第 0 版", "save": "存下一版及结果", "go": "切换到已保存的版本", "end": "选择一版验证、验证后落地，或回到第 0 版", "list": "列出实验及各版结果"}

func main() {
	app := kit.Start("aigit-line", "aigit line [OPTIONS] [PATH] [COMMAND]", "查看目录在主干上的改动")
	defer app.Recover()
	o := parseOptions(app)
	if err := run(app, o); err != nil {
		if f, ok := errors.AsType[*pathFailure](err); ok {
			app.FailPaths(f.error, f.paths)
		}
		app.Fail(kit.SystemError(err))
	}
}
func number(app *kit.App, value, label string) uint64 {
	n, err := strconv.ParseUint(strings.TrimPrefix(value, "+"), 10, 64)
	if err != nil {
		reason := "invalid digit found in string"
		if errors.Is(err, strconv.ErrRange) {
			reason = "number too large to fit in target type"
		}
		if value == "" {
			reason = "cannot parse integer from empty string"
		}
		app.UsageError("invalid value '"+value+"' for '"+label+"': "+reason, "")
	}
	return n
}
func parseOptions(app *kit.App) options {
	var o options
	flags := app.Flags
	limit := flags.String("limit", "20", "`LIMIT` 最多列多少次改动")
	only := flags.String("only", "", "`ONLY` 只反做这一路径")
	flags.BoolVar(&o.land, "land", false, "验证后落地")
	flags.BoolVar(&o.none, "none", false, "回到第 0 版")
	msg := flags.StringP("message", "m", "", "`MESSAGE` 落地说明")
	app.JSON = kit.WantsJSON()
	checkOptions(app)
	configureHelp(app)
	args := app.Parse()
	o.limit = number(app, *limit, "--limit <LIMIT>")
	dash := flags.ArgsLenAtDash()
	if len(args) > 0 && (dash == 0 || actions[args[0]] == "" && args[0] != "help") {
		o.path = args[0]
		args = args[1:]
		if dash > 0 {
			dash--
		}
	}
	if len(args) > 0 {
		if dash == 0 {
			app.UsageError("unexpected argument '"+args[0]+"' found", "aigit-line [OPTIONS] [PATH] [COMMAND]")
		}
		o.command = args[0]
		args = args[1:]
		if dash > 0 {
			dash--
		}
		if o.command == "help" {
			flags.Usage()
			os.Exit(0)
		}
		if actions[o.command] == "" {
			app.UsageError("unexpected argument '"+o.command+"' found", "aigit-line [OPTIONS] [PATH] [COMMAND]")
		}
	}
	if o.command == "try" && len(args) > 0 {
		if dash == 0 {
			message := "unexpected argument '" + args[0] + "' found"
			if trials[args[0]] != "" {
				message += "\n\n  tip: subcommand '" + args[0] + "' exists; to use it, remove the '--' before it"
			}
			app.UsageError(message, "aigit-line try [OPTIONS] [COMMAND]")
		}
		o.action = args[0]
		args = args[1:]
		if dash > 0 {
			dash--
		}
		if o.action == "help" {
			flags.Usage()
			os.Exit(0)
		}
		if trials[o.action] == "" {
			app.UsageError("unrecognized subcommand '"+o.action+"'", "aigit-line try [OPTIONS] [COMMAND]")
		}
	}
	command := strings.TrimSpace(o.command + " " + o.action)
	var labels []string
	switch command {
	case "undo":
		labels = []string{"<COMMIT>"}
	case "back":
		labels = []string{"<COMMIT>", "<PATH>"}
	case "try go":
		labels = []string{"<NUMBER>"}
	case "try start":
		labels = []string{"[DESCRIPTION]"}
	case "try save":
		labels = []string{"[RESULT]"}
	case "try end":
		labels = []string{"<NUMBER|--land|--none>"}
	}
	for _, key := range []string{"only", "land", "none", "message"} {
		if flags.Changed(key) && !(key == "only" && command == "undo" || key != "only" && command == "try end") {
			arg := "--" + key
			if key == "message" {
				arg = "-m"
			}
			app.Unexpected(command, arg, strings.Join(labels, " "))
		}
	}
	if len(args) > len(labels) {
		app.Unexpected(command, args[len(labels)], strings.Join(labels, " "))
	}
	var used []string
	if flags.Changed("only") {
		used = append(used, "--only <ONLY>")
		o.only = true
		o.path = *only
	}
	if flags.Changed("message") {
		o.message = msg
		used = append(used, "-m <MESSAGE>")
	}
	if opts := app.OptionsUsed(strings.TrimSpace(command[strings.LastIndex(command, " ")+1:])); opts != "" {
		used = append(used, strings.TrimSpace(opts))
	}
	if command == "try end" {
		var choices []string
		for i := 1; i < len(os.Args); i++ {
			arg := os.Args[i]
			if arg == "--" {
				break
			}
			if arg == "-m" || arg == "-C" || arg == "--limit" {
				i++
				continue
			}
			if arg == "--land" || arg == "--none" {
				choices = append(choices, arg)
			}
			if len(args) > 0 && dash != 0 && arg == args[0] {
				choices = append(choices, "[NUMBER]")
			}
		}
		if len(args) > 0 && dash == 0 {
			choices = append(choices, "[NUMBER]")
		}
		if len(choices) > 1 {
			conflicts := " '" + choices[1] + "'"
			if len(choices) > 2 {
				conflicts = ":\n  " + strings.Join(choices[1:], "\n  ")
			}
			app.UsageError("the argument '"+choices[0]+"' cannot be used with"+conflicts, "aigit-line try end "+strings.Join(append(used, labels...), " "))
		}
		if len(choices) == 0 {
			app.Required(command, labels, append(used, labels...))
		}
	}
	if len(args) < len(labels) && strings.HasPrefix(labels[0], "<") && command != "try end" {
		app.Required(command, labels[len(args):], append(used, labels...))
	}
	if len(args) > 0 {
		switch command {
		case "undo", "back":
			o.commit = args[0]
		case "try start", "try save":
			o.topic = &args[0]
		case "try end", "try go":
			o.number = number(app, args[0], "<NUMBER>")
		}
	}
	if command == "back" {
		o.path = args[1]
	}
	return o
}
func run(app *kit.App, o options) error {
	if o.command == "settings" {
		app.SaySettings(kit.Enabled("line", true, "显示各目录线的实验状态"))
		return nil
	}
	start, err := app.Dir()
	if err != nil {
		return err
	}
	git, err := kit.Discover(start)
	if err != nil {
		return err
	}
	root := git.WorkTree
	if root == "" {
		if !slices.Contains([]string{"install", "uninstall", "status"}, o.command) {
			return kit.Errorf("not_a_worktree", "请在 Git 工作目录中运行 aigit line")
		}
		root = git.CommonDir
	}
	start, err = filepath.Abs(start)
	if err != nil {
		return err
	}
	start, err = filepath.EvalSymlinks(start)
	if err != nil {
		return err
	}
	r := repo{git, root, start, app}
	switch o.command {
	case "":
		return r.history(o.path, o.limit)
	case "undo", "back":
		if o.command == "undo" && !o.only {
			args := []string{"revert", o.commit}
			if app.JSON {
				args = append(args, "--json")
			}
			return kit.AigitPipe(root, args...)
		}
		return r.scoped(o)
	case "try":
		return r.trial(o)
	case "status":
		return r.status()
	case "install", "uninstall":
		return r.register(o.command == "install")
	}
	return nil
}
func (r *repo) scope(path string) (string, error) {
	absolute := path
	if !filepath.IsAbs(path) {
		absolute = filepath.Join(r.start, path)
	}
	rel, err := filepath.Rel(r.root, absolute)
	if err != nil || rel == ".." || strings.HasPrefix(rel, ".."+string(filepath.Separator)) {
		return "", kit.Errorf("path", "路径必须在当前工作目录内")
	}
	if rel == "." {
		return "", nil
	}
	rel = filepath.ToSlash(rel)
	for s := range strings.SplitSeq(rel, "/") {
		if strings.EqualFold(s, ".git") {
			return "", kit.Errorf("path", "路径不能指向 Git 元数据")
		}
	}
	return rel, nil
}
func inScope(path, scope string) bool {
	return scope == "" || path == scope || strings.HasPrefix(path, scope+"/")
}
func (r *repo) tree(object string) (string, error) {
	data, err := r.Run(nil, "rev-parse", object+"^{tree}")
	return strings.TrimSpace(string(data)), err
}
func (r *repo) commitTree(tree, parent, message string) (string, error) {
	args := []string{"commit-tree", tree}
	if parent != "" {
		args = append(args, "-p", parent)
	}
	env := []string{"GIT_AUTHOR_NAME=aigit-line", "GIT_AUTHOR_EMAIL=aigit-line@aigit.local", "GIT_COMMITTER_NAME=aigit-line", "GIT_COMMITTER_EMAIL=aigit-line@aigit.local"}
	data, _, err := r.WorkGit(r.root, "创建目录线提交", env, []byte(message), args...)
	return strings.TrimSpace(string(data)), err
}
func (r *repo) merge(base, ours, theirs string) (string, error) {
	if ours == base {
		return theirs, nil
	}
	if theirs == base || ours == theirs {
		return ours, nil
	}
	base, err := r.commitTree(base, "", "目录线合并基线")
	if err != nil {
		return "", err
	}
	ours, err = r.commitTree(ours, base, "目录线合并当前侧")
	if err != nil {
		return "", err
	}
	theirs, err = r.commitTree(theirs, base, "目录线合并目标侧")
	if err != nil {
		return "", err
	}
	out, code, err := r.WorkGit(r.root, "计算三方合并", nil, nil, "merge-tree", "--write-tree", "--name-only", "--no-messages", "-z", ours, theirs)
	records := records(out)
	if code == 1 {
		paths := []string{"."}
		if len(records) > 1 {
			paths = records[1:]
			slices.Sort(paths)
			paths = slices.Compact(paths)
		}
		return "", failure("conflict", "三方合并有冲突，未写入", paths)
	}
	if err != nil {
		return "", err
	}
	if len(records) == 0 {
		return "", kit.Errorf("git", "Git 没有返回合并树")
	}
	return records[0], nil
}
func (r *repo) scoped(o options) error {
	scope, err := r.scope(o.path)
	if err != nil {
		return err
	}
	commit, err := r.Commit(o.commit)
	if err != nil {
		return err
	}
	if commit == "" {
		return kit.Errorf("commit", "找不到指定提交")
	}
	changes, err := r.changed(commit)
	if err != nil {
		return err
	}
	others := slices.DeleteFunc(changes, func(path string) bool { return inScope(path, scope) })
	work, err := r.openWork()
	if err != nil {
		return err
	}
	defer work.close()
	target, err := r.tree(commit)
	if err != nil {
		return err
	}
	if o.only {
		parent, err := r.Commit(commit + "^1")
		if err != nil {
			return err
		}
		var base string
		if parent != "" {
			base, err = r.tree(parent)
		} else {
			data, e := r.Run([]byte{}, "mktree")
			base, err = strings.TrimSpace(string(data)), e
		}
		if err != nil {
			return err
		}
		target, err = r.merge(target, work.tree, base)
		if err != nil {
			return err
		}
	}
	paths, err := work.apply(target, scope)
	if err != nil {
		return err
	}
	text := fmt.Sprintf("已修改 %d 个文件", len(paths))
	if len(paths) > 0 {
		text += "\n" + strings.Join(paths, "\n")
	}
	if len(others) > 0 {
		text += "\n这次改动还涉及以下文件，请一起验证\n" + strings.Join(others, "\n")
	}
	r.app.Say(map[string]any{"ok": true, "commit": commit, "path": filepath.FromSlash(scope), "files": paths, "other_files": others}, text)
	return nil
}
