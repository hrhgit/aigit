package main

import (
	"errors"
	"fmt"

	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type options struct {
	cmd, name, how, kind, area, title, repro, impact, cause, want, status string
	version, from, what                                                   *string
	all, main, full                                                       bool
}

var commands = map[string]string{
	"new":       "新建一条，写进当前工作目录，随改动一起提交",
	"list":      "列出没解决的问题和候选",
	"seen":      "又碰到了，补一行时间、机器和版本",
	"close":     "了结一条。和修复放在同一个提交里",
	"skip":      "这个候选不值得记，以后不再提",
	"report":    "整理成可以发给别的项目的一份，只打印不发送",
	"install":   "在这个仓库里启用自动收集和提醒",
	"uninstall": "撤掉自动收集和提醒",
	"status":    "有没有启用自动收集",
	"settings":  "列出可以设置的项（供 aigit settings 调用）",
	"on-event":  "", "_tick": "",
}

func main() {
	app := kit.Start("aigit-issue", "aigit issue [OPTIONS] <COMMAND>", "记下发现但当次不修的问题，和干活时碰到的缺功能")
	defer app.Recover()
	o := parseOptions(app)
	if err := run(app, o); err != nil {
		app.Fail(kit.SystemError(err))
	}
}
func parseOptions(app *kit.App) options {
	var o options
	flags := app.Flags
	app.JSON = kit.WantsJSON()
	cmd := kit.FirstCommand()
	if cmd == "help" {
		cmd = kit.HelpCommand()
	}
	app.StrictOptions = true
	switch cmd {
	case "new":
		app.UsageTail = "--area <AREA> --title <TITLE> [OPTIONS] <NAME>"

	case "close":
		app.UsageTail = "[OPTIONS] <NAME> <HOW>"
	case "seen":
		app.UsageTail = "[OPTIONS] <NAME>"
	case "skip":
		app.UsageTail = "[OPTIONS] <ID>"
	case "report":
		app.UsageTail = "[OPTIONS] <NAME>"

	}
	allowed := map[string]string{}
	switch cmd {
	case "new":
		allowed = map[string]string{"kind": "KIND", "area": "AREA", "title": "TITLE", "what": "WHAT", "repro": "REPRO", "impact": "IMPACT", "cause": "CAUSE", "want": "WANT", "from": "FROM", "version": "VERSION"}
	case "list":
		allowed = map[string]string{"kind": "KIND", "area": "AREA"}
		flags.BoolVar(&o.all, "all", false, "已经了结的也列")
		flags.BoolVar(&o.main, "main", false, "看主干上的")
	case "seen":
		allowed = map[string]string{"from": "FROM", "version": "VERSION"}
	case "close":
		allowed = map[string]string{"as": "STATUS"}
	case "report":
		flags.BoolVar(&o.full, "full", false, "代码和路径也留着")
	}
	descriptions := map[string]string{
		"kind": "故障 bug 或需求 need", "area": "归哪一块，包名或目录名", "title": "一句话说清现象", "what": "看到了什么，或卡在哪一步", "repro": "怎样能再次看到", "impact": "耽误什么，怎么绕过", "cause": "已知原因", "want": "想达到的效果，需求必填", "from": "从这个候选来", "version": "在哪个版本上看到的，默认当前提交", "as": "fixed、wontfix 或 duplicate，默认 fixed",
	}
	values := map[string]*string{}
	for _, key := range []string{"kind", "area", "title", "what", "repro", "impact", "cause", "want", "from", "version", "as"} {
		if label := allowed[key]; label != "" {
			values[key] = flags.String(key, "", "`"+label+"` "+descriptions[key])
		}
	}
	var args []string
	if cmd != "" && cmd != "help" && commands[cmd] == "" && cmd != "on-event" && cmd != "_tick" {
		app.UsageError("unrecognized subcommand '"+cmd+"'", "aigit-issue [OPTIONS] <COMMAND>")
	}
	o.cmd, args = app.Command(commands, "on-event", "_tick")
	if flags.ArgsLenAtDash() == 0 {
		app.UsageError("unexpected argument '"+o.cmd+"' found\n\n  tip: subcommand '"+o.cmd+"' exists; to use it, remove the '--' before it", "aigit-issue [OPTIONS] <COMMAND>")
	}
	if o.cmd == "" {
		app.UsageError("'aigit-issue' requires a subcommand but one was not provided\n  [subcommands: new, list, seen, close, skip, report, install, uninstall, status, settings, on-event, _tick, help]", "aigit-issue [OPTIONS] <COMMAND>")
	}
	value := func(key string) string {
		if v := values[key]; v != nil {
			return *v
		}
		return ""
	}
	given := func(key string) *string {
		if flags.Changed(key) {
			return values[key]
		}
		return nil
	}
	o.kind, o.area, o.title = value("kind"), value("area"), value("title")
	o.repro, o.impact, o.cause, o.want = value("repro"), value("impact"), value("cause"), value("want")
	o.what, o.from, o.version = given("what"), given("from"), given("version")
	o.status = value("as")
	if o.cmd == "new" && !flags.Changed("kind") {
		o.kind = "bug"
	}
	if o.cmd == "close" && !flags.Changed("as") {
		o.status = "fixed"
	}
	if flags.Changed("kind") && o.kind != "bug" && o.kind != "need" {
		app.UsageError("invalid value '"+o.kind+"' for '--kind <KIND>'\n  [possible values: bug, need]", "")
	}
	if flags.Changed("as") && !slices.Contains([]string{"fixed", "wontfix", "duplicate"}, o.status) {
		app.UsageError("invalid value '"+o.status+"' for '--as <STATUS>'\n  [possible values: fixed, wontfix, duplicate]", "")
	}
	var positional, used, missing []string
	switch o.cmd {
	case "new", "seen", "report":
		positional = []string{"<NAME>"}
	case "close":
		positional = []string{"<NAME>", "<HOW>"}
	case "skip":
		positional = []string{"<ID>"}
	}
	if o.cmd == "new" {
		for _, key := range []string{"area", "title"} {
			label := "--" + key + " <" + allowed[key] + ">"
			used = append(used, label)
			if !flags.Changed(key) {
				missing = append(missing, label)
			}
		}
	}
	after := false
	for _, arg := range os.Args[1:] {
		if !after && arg == o.cmd {
			after = true
			continue
		}
		if arg == "--" {
			break
		}
		if !after {
			continue
		}
		if arg == "--json" {
			used = append(used, arg)
			continue
		}
		if strings.HasPrefix(arg, "-C") {
			used = append(used, "-C <目录>")
			continue
		}
		key, _, _ := strings.Cut(arg, "=")
		name, ok := strings.CutPrefix(key, "--")
		if ok && allowed[name] != "" && name != "area" && name != "title" {
			used = append(used, key+" <"+allowed[name]+">")
		}
	}

	if len(args) > len(positional) {
		app.Unexpected(o.cmd, args[len(positional)], strings.Join(positional, " "))
	}
	used = append(used, positional[:len(args)]...)
	app.Required(o.cmd, append(missing, positional[len(args):]...), append(used, positional[len(args):]...))
	if len(args) > 0 {
		o.name = args[0]
	}
	if len(args) > 1 {
		o.how = args[1]
	}
	return o
}
func run(app *kit.App, o options) error {
	if o.cmd == "settings" {
		setting := func(key, typ, value, title string) kit.Setting {
			return kit.Setting{Key: "aigit-issue." + key, Scope: "repo", Type: typ, Default: &value, Group: "问题记录", Title: title}
		}
		app.SaySettings(kit.Enabled("issue", true, "攒反复出现的问题，落地后提醒记下"), setting("dir", "text", defaultDir, "问题放在仓库的哪个目录"), setting("collect", "switch", "true", "自动攒反复出现的候选"), setting("tell", "switch", "true", "落地后把新候选告诉 agent"))
		return nil
	}
	start, err := app.Dir()
	if err != nil {
		return err
	}
	r, err := open(start)
	if err != nil {
		return err
	}
	switch o.cmd {
	case "new":
		return r.create(app, o)
	case "list":
		return r.list(app, o)
	case "seen", "close":
		return r.modify(app, o)
	case "skip":
		what, err := r.settle(o.name)
		if err != nil {
			return err
		}
		app.Say(map[string]any{"ok": true, "id": o.name}, "不再提："+what)
	case "report":
		f, err := r.read(false)
		if err != nil {
			return err
		}
		i, err := f.pick(o.name)
		if err != nil {
			return err
		}
		text := r.report(i, o.full)
		app.Say(map[string]any{"ok": true, "text": text}, text+"\n（没有发送。看过没有不该给出去的内容，再自己发。）")
	case "install", "uninstall", "status":
		return r.registration(app, o.cmd)
	case "on-event":
		return r.events()
	case "_tick":
		return r.tick()
	}
	return nil
}

var validName = regexp.MustCompile("^[a-z0-9-]{1,60}$")

func (r *repo) create(app *kit.App, o options) error {
	if (o.kind == "need") == (strings.TrimSpace(o.want) == "") {
		return kit.Errorf("argument", "需求要用 --want 写想达到的效果，故障不写 --want")
	}
	var what string
	if o.from != nil {
		s, err := r.readState()
		if err != nil {
			return err
		}
		signal, err := s.get(*o.from)
		if err != nil {
			return err
		}
		what = signal.What
	}
	if o.what != nil {
		what = *o.what
	} else if o.from == nil {
		return kit.Errorf("argument", "用 --what 写看到了什么")
	}
	if !validName.MatchString(o.name) {
		return kit.Errorf("argument", "短名用小写英文、数字和短横，最多 60 个字符")
	}
	for _, v := range []string{o.area, o.title} {
		if strings.TrimSpace(v) == "" || strings.ContainsAny(v, "\n\r") {
			return kit.Errorf("argument", "--area 和 --title 各写一行，不能空着")
		}
	}
	f, err := r.read(false)
	if err != nil {
		return err
	}
	date, seen, err := r.seenNow(o.version)
	if err != nil {
		return err
	}
	file := date + "-" + o.name + ".md"
	dir, err := r.folder()
	if err != nil {
		return err
	}
	if err := os.MkdirAll(dir, 0777); err != nil {
		return err
	}
	out, err := os.OpenFile(filepath.Join(dir, file), os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0666)
	if os.IsExist(err) {
		return kit.Errorf("exists", "今天已经有一条 %s，换个短名", file)
	}
	if err != nil {
		return err
	}
	_, err = out.WriteString(render(o, seen, what))
	if err = errors.Join(err, out.Close()); err != nil {
		return err
	}
	if o.from != nil {
		if _, err := r.settle(*o.from); err != nil {
			return err
		}
	}
	path := r.dir + "/" + file
	text := "已写好 " + path + "，随这次改动一起提交。"
	near := similar(f.issues, o.name, o.title, strings.TrimSpace(o.area))
	if len(near) > 0 {
		text += "\n相近的几条。如果是同一件事，删掉刚建的，改用 aigit issue seen <那一条>："
	}
	var matches []map[string]string
	for _, i := range near {
		text += "\n" + i.line()
		matches = append(matches, map[string]string{"name": i.Name, "path": i.Path, "status": i.Status, "kind": i.Kind, "title": i.Title})
	}
	app.Say(map[string]any{"ok": true, "path": path, "similar": matches}, text)
	return nil
}
func (r *repo) modify(app *kit.App, o options) error {
	var seen string
	if o.cmd == "seen" {
		_, value, err := r.seenNow(o.version)
		if err != nil {
			return err
		}
		seen = value
	}
	f, err := r.read(false)
	if err != nil {
		return err
	}
	i, err := f.pick(o.name)
	if err != nil {
		return err
	}
	dir, err := r.folder()
	if err != nil {
		return err
	}
	file := filepath.Join(dir, filepath.Base(i.Path))
	bytes, err := os.ReadFile(file)
	if err != nil {
		return err
	}
	if !utf8.Valid(bytes) {
		return kit.Errorf("io", "stream did not contain valid UTF-8")
	}
	text, ok := edit(string(bytes), seen, o.status, o.how)
	if !ok || o.cmd == "close" && i.Status != "open" {
		return kit.Errorf("closed", "%s 已经是 %s，没有改", i.Name, i.Status)
	}
	if err := os.WriteFile(file, []byte(text), 0666); err != nil {
		return err
	}
	if o.cmd == "close" {
		app.Say(map[string]any{"ok": true, "path": i.Path, "status": o.status}, fmt.Sprintf("已改成 %s：%s\n和修复放在同一个提交里。", o.status, i.Path))
	} else {
		if o.from != nil {
			if _, err := r.settle(*o.from); err != nil {
				return err
			}
		}
		app.Say(map[string]any{"ok": true, "path": i.Path, "seen": seen}, "已补上这次："+i.Path)
	}
	return nil
}
func (r *repo) list(app *kit.App, o options) error {
	f, err := r.read(o.main)
	if err != nil {
		return err
	}
	s, err := r.readState()
	if err != nil {
		return err
	}
	candidates := s.candidates(time.Now().Unix())
	var lines []string
	var issues []issue
	for _, i := range f.issues {
		if !o.all && i.Status != "open" || app.Flags.Changed("area") && i.Area != o.area || o.kind != "" && i.Kind != o.kind {
			continue
		}
		issues = append(issues, i)
		lines = append(lines, i.line())
	}
	if len(lines) == 0 {
		lines = append(lines, "没有记着的问题。")
	}
	if len(f.broken) > 0 {
		lines = append(lines, "写法不对，要改：")
	}
	for _, b := range f.broken {
		lines = append(lines, "  "+b.Path+"："+b.Why)
	}
	if len(candidates) > 0 {
		lines = append(lines, "反复出现、还没记的候选：")
	}
	for _, c := range candidates {
		lines = append(lines, c.line())
	}
	app.Say(map[string]any{"ok": true, "dir": r.dir, "issues": issues, "broken": f.broken, "candidates": candidates}, strings.Join(lines, "\n"))
	return nil
}
