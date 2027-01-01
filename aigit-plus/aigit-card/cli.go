package main

import (
	"fmt"
	"maps"
	"os"
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

var commands = map[string]string{
	"aliases":          "查看派卡快捷词",
	"watch":            "按条件自动派工",
	"new":              "开任务卡",
	"edit":             "改任务卡",
	"done":             "写结果",
	"drop":             "放弃任务卡",
	"stop":             "暂停任务卡",
	"continue":         "继续任务卡",
	"ls":               "列出任务卡",
	"show":             "查看一张卡",
	"say":              "给执行会话补话",
	"move":             "换机交接",
	"install":          "登记任务卡",
	"settings":         "查看设置",
	"uninstall":        "撤掉登记",
	"status":           "查看任务卡状态",
	"retry":            "",
	"dispatch-state":   "",
	"start":            "",
	"end":              "",
	"follow-up":        "",
	"launched":         "",
	"agent-turn-start": "",
	"agent-on-write":   "",
	"agent-origin":     "",
	"multi-facts":      "",
	"_tick":            "",
}

var watches = map[string]string{
	"new":      "登记自动派工规则",
	"ls":       "列出规则",
	"check":    "检查规则并派卡",
	"stop":     "暂停规则",
	"continue": "恢复规则",
	"drop":     "删除规则",
}

type action struct {
	name                                 string
	ids                                  []string
	plan                                 plan
	by, replaces, appendTo               *string
	paused                               bool
	also, parts                          []string
	op                                   operation
	options                              watchOptions
	all, summary, ack, allMachines       bool
	related, revision                    *string
	expect, wait, at, log, problem, drop *string
	checkAt, orderAt                     *int64
	fresh, syncDir, steer                bool
	agent, key, text                     *string
}

func (a *action) id() string {
	if len(a.ids) == 0 {
		return ""
	}
	return a.ids[0]
}

// 选项缺省时用 nil，显式传入空值也要保留。
type arguments struct {
	*kit.App
	apply    []func()
	required []string
}

func (b *arguments) str(v **string, name, help string) {
	p := b.Flags.String(name, "", help)
	b.apply = append(b.apply, func() {
		if b.Flags.Changed(name) {
			*v = p
		}
	})
}

func (b *arguments) number(v **int64, name string) {
	p := b.Flags.String(name, "", "时间戳")
	b.apply = append(b.apply, func() {
		if b.Flags.Changed(name) {
			n, err := strconv.ParseInt(*p, 10, 64)
			if err != nil {
				b.Misused("--%s 需要整数", name)
			}
			*v = &n
		}
	})
}

func (b *arguments) require(v **string, name, help string) {
	b.str(v, name, help)
	b.required = append(b.required, name)
}

func (b *arguments) conflict(name string, others ...string) {
	if b.Flags.Changed(name) {
		for _, other := range others {
			if b.Flags.Changed(other) {
				b.Misused("--%s 和 --%s 不能一起用", name, other)
			}
		}
	}
}

func (b *arguments) model(model, effort, speed **string) {
	b.str(model, "model", "模型名或快捷词，见 aigit card aliases")
	b.str(effort, "effort", "思考强度")
	b.str(speed, "speed", "速度 standard 或 fast")
	b.apply = append(b.apply, func() {
		if *speed != nil && **speed != "standard" && **speed != "fast" {
			b.Misused("--speed 请选择 standard 或 fast")
		}
	})
}

func (b *arguments) planFlags(p *plan) {
	b.str(&p.Title, "title", "短标题，15 个字以内，列表和提醒里用它代替目标")
	b.str(&p.Goal, "goal", "要做成什么，只写一行。步骤和背景放 --plan")
	b.str(&p.DoneWhen, "done-when", "怎样算做完，包括要跑通哪些测试")
	b.str(&p.Plan, "plan", "步骤、背景和先读哪些文件")
	b.Flags.StringArrayVar(&p.Bounds, "bound", nil, "不能越过的边界，一条写一个")
	b.Flags.StringArrayVar(&p.Files, "file", nil, "预计要改的文件或目录，仓库相对路径")
	b.Flags.StringArrayVar(&p.Alters, "alters", nil, "会改变的接口、格式或数值含义")
	b.Flags.StringArrayVar(&p.Tests, "test-change", nil, "已有测试的预期怎么变")
	texts := b.Flags.StringArray("part", nil, "分成几个模块，做完一个就落地，写成 名字=说明，一条写一个")
	b.apply = append(b.apply, func() {
		parts, err := parseParts(*texts)
		if err != nil {
			b.Misused("%s", kit.AsError(err).Message)
		}
		p.Parts = parts
	})
	b.Flags.StringArrayVar(&p.After, "after", nil, "要等哪张卡做完并落地才开始，只等一个模块写 卡号:模块名")
	b.str(&p.Follows, "follows", "接着哪张已结束的卡做")
	b.str(&p.To, "to", "派给哪家 agent")
	b.model(&p.Model, &p.Effort, &p.Speed)
	b.str(&p.On, "on", "在哪台机器上做")
}

func (a *action) flags(b *arguments) {
	f := b.Flags
	op := &a.op
	switch a.name {
	case "new", "edit", "watch new":
		b.planFlags(&a.plan)
		if a.name == "edit" {
			f.StringArrayVar(&a.also, "also", nil, "同时修改的其他任务卡号")
			op.Op = "edit"
			op.Plan = &a.plan
			return
		}
		b.str(&a.appendTo, "append", "追加给原会话")
		if a.name == "watch new" {
			a.options.flags(b)
			return
		}
		b.str(&a.replaces, "replaces", "接替并关闭旧卡")
		f.BoolVar(&a.paused, "paused", false, "派出时先暂停，等 card continue 后再排队")
		b.str(&a.by, "by", "发卡会话")
	case "stop", "drop", "done":
		op.Op = a.name
		if a.name == "stop" {
			b.str(&op.Blocked, "blocked", "遇到的阻碍")
			return
		}
		if a.name == "drop" {
			b.str(&op.Result, "result", "原因")
			return
		}
		b.str(&op.Result, "result", "做成了什么")
		f.StringArrayVar(&a.parts, "part", nil, "只标记这个模块做完并马上落地，卡继续开着")
		f.StringArrayVar(&op.Lesson, "lesson", nil, "走不通的路")
		f.StringArrayVar(&op.Left, "left", nil, "没做完或没验证的事")
	case "continue", "move":
		d := &destination{}
		if a.name == "move" {
			b.require(&op.On, "on", "交给哪台机器")
			b.str(&d.To, "to", "交给哪家 agent")
		} else {
			b.str(&op.Say, "say", "继续时补的话")
		}
		b.model(&d.Model, &d.Effort, &d.Speed)
		b.apply = append(b.apply, func() {
			if a.name == "move" {
				op.Op = "move"
				if d.To != nil || d.requested() {
					op.Destination = d
				}
			} else if d.requested() {
				op.Op = "resume_configured"
				op.Settings = &d.settings
			} else {
				op.Op = "resume"
			}
		})
	case "retry":
		b.str(&a.wait, "wait", "等待原因")
		b.number(&a.checkAt, "check-at")
		b.require(&a.expect, "expect", "派工版本")
		b.number(&a.orderAt, "order-at")
	case "start":
		b.require(&a.at, "dir", "工作目录")
		b.str(&a.log, "log", "日志文件")
		b.str(&a.expect, "expect", "派工版本")
		f.BoolVar(&a.fresh, "fresh-session", false, "新开会话")
		f.BoolVar(&a.syncDir, "sync-dir", false, "同步工作目录")
	case "end":
		b.str(&a.problem, "error", "错误")
		b.str(&a.drop, "dropped", "放弃原因")
		b.str(&op.Blocked, "blocked", "暂停原因")
		b.require(&a.expect, "expect", "派工版本")
	case "ls":
		f.BoolVar(&a.all, "all", false, "包括已结束的卡")
		f.BoolVar(&a.summary, "summary", false, "只看摘要")
		b.str(&a.related, "related", "查看相关任务卡")
		b.str(&a.revision, "if-revision", "只在版本变化时列出")
	case "show":
		a.showFlags(b)
	case "say", "follow-up":
		if a.name == "follow-up" {
			b.require(&a.agent, "agent", "会话")
			b.str(&a.key, "key", "消息编号")
			b.Flags.StringArrayVar(&a.plan.Claims, "watch-key", nil, "同一次规则触发的编号")
			f.BoolVar(&a.steer, "steer", false, "立即补话")
		}
		b.require(&a.text, "text", "要补的话")
	case "status":
		f.BoolVar(&a.allMachines, "all-machines", false, "包括其他机器")
	}
}

func (a *action) showFlags(b *arguments) {
	f := b.Flags
	op := &a.op

	op.Op = "read"
	f.BoolVar(&a.ack, "ack", false, "确认已看到结果")
	recent := f.String("recent", "", "最近几轮，省略数量时取 5 轮")
	f.Lookup("recent").NoOptDefVal = "5"
	b.apply = append(b.apply, func() {
		if f.Changed("recent") {
			n, err := strconv.Atoi(*recent)
			if err != nil || n < 0 {
				b.Misused("--recent 需要非负整数")
			}
			op.Recent = &n
		}
	})
	f.BoolVar(&op.Full, "full", false, "查看完整记录")
	f.BoolVar(&op.Log, "log", false, "查看日志")
}

func (a *action) validate(b *arguments) {
	for _, apply := range b.apply {
		apply()
	}
	for _, name := range b.required {
		if !b.Flags.Changed(name) {
			b.Misused("需要 --%s", name)
		}
	}
	if a.name == "done" && len(a.parts) == 0 && a.op.Result == nil {
		b.Misused("需要 --result")
	}
	if a.name == "done" {
		b.conflict("part", "result", "lesson", "left")
	}
	lo, hi := 0, 0
	switch a.name {
	case "edit", "done", "drop", "stop":
		hi = 1
		if len(a.also) > 0 {
			lo = 1
		}
	case "dispatch-state":
		lo, hi = 1, len(a.ids)
	case "watch stop", "watch continue", "watch drop", "show", "move", "say", "continue", "retry", "start", "end":
		lo, hi = 1, 1
	}
	if len(a.ids) < lo {
		b.Misused("需要卡号或规则号")
	}
	if len(a.ids) > hi {
		b.Misused("多余的参数 %s", a.ids[hi])
	}
	b.conflict("append", "replaces", "follows", "to", "on", "model", "effort", "speed")
	b.conflict("related", "summary", "all")
	b.conflict("dropped", "error", "blocked")
	b.conflict("blocked", "error")
	if a.syncDir && a.expect == nil {
		b.Misused("--sync-dir 需要 --expect")
	}
	if a.revision != nil && !a.all {
		b.Misused("--if-revision 需要 --all")
	}
}

func parse(app *kit.App) *action {
	b := &arguments{App: app}
	// 两级命令共用 -C 和 --json。只为选中的命令登记其参数。
	var names []string
	for i := 1; i < len(os.Args); i++ {
		arg := os.Args[i]
		if arg == "-C" {
			i++
			continue
		}
		if strings.HasPrefix(arg, "-") {
			continue
		}
		if arg == "help" {
			os.Args[i] = "--help"
			continue
		}
		names = append(names, arg)
		if arg != "watch" || len(names) == 2 {
			break
		}
	}
	a := &action{name: strings.Join(names, " ")}
	a.flags(b)
	// pflag 的可选参数只接受等号。follow-up 的正文可以用连字符开头。
	if a.name == "show" || a.name == "follow-up" {
		for i := 1; i+1 < len(os.Args) && os.Args[i] != "--"; i++ {
			if os.Args[i] == "-C" {
				i++
				continue
			}
			if a.name == "show" && os.Args[i] == "--recent" && !strings.HasPrefix(os.Args[i+1], "-") ||
				a.name == "follow-up" && os.Args[i] == "--text" {
				os.Args[i] += "=" + os.Args[i+1]
				os.Args = slices.Delete(os.Args, i+1, i+2)
				break
			}
		}
	}
	app.Flags.Usage = func() {
		if a.name == "" || a.name == "watch" {
			cmds := commands
			prefix := "aigit card"
			if a.name == "watch" {
				cmds = watches
				prefix += " watch"
			}
			kit.Line("用法：" + prefix + " <命令> [选项]\n\n命令：")
			for _, n := range slices.Sorted(maps.Keys(cmds)) {
				if cmds[n] != "" {
					kit.Line(fmt.Sprintf("  %-12s %s", n, cmds[n]))
				}
			}
		} else {
			kit.Line("用法：aigit card " + a.name + " [选项]")
		}
		kit.Line("\n选项：\n" + app.OptionsText())
	}
	app.CheckOptions()
	if a.name == "new" {
		app.Flags.Lookup("by").Hidden = true
	}
	args := app.Parse()
	if len(args) == 0 || a.name == "watch" {
		app.Misused("请指定命令")
	}
	_, ok := commands[args[0]]
	if args[0] == "watch" && len(args) > 1 {
		_, ok = watches[args[1]]
	}
	if !ok || len(args) < len(names) || !slices.Equal(args[:len(names)], names) {
		app.Misused("未知命令 %s", a.name)
	}
	a.ids = args[len(names):]
	a.validate(b)
	return a
}
