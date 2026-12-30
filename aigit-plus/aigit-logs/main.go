// aigit-logs 把一个仓库里各插件的日志按时间合起来看。日志怎么写见 docs/plugins/logs.md。
package main

import (
	"fmt"
	"slices"
	"strconv"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// filter 是要看哪些日志。查别的机器时原样发过去，字段名和写法不能改。
type filter struct {
	Plugins []string  `json:"plugins"`
	Level   kit.Level `json:"level"`
	Since   *duration `json:"since"` // 毫秒
	Code    *string   `json:"code"`
	Grep    *string   `json:"grep"`
	Limit   uint64    `json:"limit"`
}

type answer struct {
	Rows    []kit.Row `json:"rows"`
	Earlier uint64    `json:"earlier"` // 没列出的条数
}

func main() {
	app := kit.Start("aigit-logs", "aigit logs [选项] [插件]...", "按时间查看各插件记下的报错、警告和决定。插件可以写多个，如 agent")
	defer app.Recover()
	on := app.Flags.String("on", "", "查看指定`机器`的日志")
	enableRemote := app.Flags.Bool("enable-remote", false, "登记本机的跨机日志查询")
	level := kit.LevelWarn
	app.Flags.Var(option(&level, kit.ParseLevel), "level", "至少多严重，`级别`写 info、warn 或 error。info 连正常的决定也列出来")
	var since duration
	app.Flags.Var(option(&since, parseDuration), "since", "只看最近这么久，`时长`如 30m、2h、3d")
	code := app.Flags.String("code", "", "只看这个`错误码`")
	grep := app.Flags.String("grep", "", "目录、会话或正文里含有这段`文字`，比如会话号或改动号")
	limit := app.Flags.Uint64P("limit", "n", 50, "最多列出最近多少条，`条数`写 0 是不限")
	plugins := app.Parse()

	if *enableRemote && (app.Flags.Changed("on") || len(plugins) > 0) {
		app.Misused("--enable-remote 不能和 --on 或插件名一起用")
	}
	given := func(name string, value *string) *string {
		if app.Flags.Changed(name) {
			return value
		}
		return nil
	}
	want := filter{Plugins: plugins, Level: level, Code: given("code", code), Grep: given("grep", grep), Limit: *limit}
	if app.Flags.Changed("since") {
		want.Since = &since
	}
	if err := run(app, given("on", on), *enableRemote, want); err != nil {
		app.Fail(err, "log_pending", "offline", "no_remote_logs", "no_multi", "not_registered")
	}
}

func run(app *kit.App, on *string, enableRemote bool, want filter) error {
	command := ""
	if on == nil && app.JSON && len(want.Plugins) == 1 {
		command = want.Plugins[0]
	}
	if command == "settings" {
		app.SaySettings(
			kit.SharedFact("logs", false, "跨机日志查询"),
			kit.SharedRefresh("logs", refreshSeconds, "隔多少秒登记日志查询能力"),
		)
		return nil
	}
	dir, err := app.Dir()
	if err != nil {
		return err
	}
	git, err := kit.Discover(dir)
	if err != nil {
		return err
	}
	if !git.HasLogs() {
		return kit.Errorf("not_aigit", "这里不是用着 aigit 的仓库")
	}
	if command == "multi-facts" {
		said, err := serve(git)
		if err == nil {
			app.Say(said, "")
		}
		return err
	}
	if enableRemote {
		if err := install(git, dir); err != nil {
			return err
		}
		app.Say(map[string]any{"ok": true}, "已登记本机的跨机日志查询")
		return nil
	}
	var found *answer
	machine := ""
	if on != nil {
		if found, machine, err = query(git, dir, *on, want); err != nil {
			return err
		}
	}
	if found == nil {
		found = want.pick(git.Logs())
	}
	data := map[string]any{"ok": true, "rows": found.Rows, "earlier": found.Earlier}
	text := render(found)
	if machine != "" {
		data["machine"] = machine
		text = fmt.Sprintf("机器 %s（%s）\n%s", *on, machine, text)
	}
	app.Say(data, text)
	return nil
}

func (f *filter) pick(rows []kit.Row) *answer {
	from := uint64(0)
	if now := kit.NowMS(); f.Since != nil && uint64(*f.Since) < now {
		from = now - uint64(*f.Since)
	}
	var picked []kit.Row
	for _, row := range rows {
		if f.wants(&row, from) {
			picked = append(picked, row)
		}
	}
	earlier := uint64(0)
	if n := uint64(len(picked)); f.Limit > 0 && n > f.Limit {
		earlier = n - f.Limit
	}
	return &answer{Rows: picked[earlier:], Earlier: earlier}
}

func (f *filter) wants(row *kit.Row, from uint64) bool {
	contains := func(text *string) bool { return text != nil && strings.Contains(*text, *f.Grep) }
	return row.Level >= f.Level && row.Last() >= from &&
		(len(f.Plugins) == 0 || slices.ContainsFunc(f.Plugins, func(name string) bool { return isFrom(row, name) })) &&
		(f.Code == nil || row.Code != nil && *row.Code == *f.Code) &&
		(f.Grep == nil || contains(&row.Text) || contains(row.Dir) || contains(row.Agent))
}

// isFrom 认 agent 和 aigit-agent 两种写法。agent 也包括各宿主的 aigit-agent-claude 等。
func isFrom(row *kit.Row, name string) bool {
	program := strings.TrimPrefix(row.Program, "aigit-")
	name = strings.TrimPrefix(name, "aigit-")
	return program == name || name == "agent" && strings.HasPrefix(program, "agent-")
}

func render(found *answer) string {
	if len(found.Rows) == 0 {
		return "没有符合的日志"
	}
	var lines []string
	if found.Earlier > 0 {
		lines = append(lines, fmt.Sprintf("更早的还有 %d 条，加 -n 0 全列出来", found.Earlier))
	}
	for _, row := range found.Rows {
		head := fmt.Sprintf("%s %s %s", utc(row.Last()), levelText(row.Level), row.Program)
		for _, part := range []*string{row.Cmd, row.Code} {
			if part != nil {
				head += fmt.Sprintf(" [%s]", *part)
			}
		}
		if row.Count != nil {
			head += fmt.Sprintf("（共 %d 次，从 %s 起）", *row.Count, utc(row.TimeMS))
		}
		lines = append(lines, head)
		for line := range strings.Lines(row.Text) {
			lines = append(lines, "    "+strings.TrimRight(line, "\r\n"))
		}
		var place []string
		for _, part := range []*string{row.Dir, row.Agent, row.At} {
			if part != nil {
				place = append(place, *part)
			}
		}
		if len(place) > 0 {
			lines = append(lines, "    "+strings.Join(place, "  "))
		}
	}
	return strings.Join(lines, "\n")
}

func utc(ms uint64) string { return kit.UTCTime(int64(ms / 1000)) }

func levelText(level kit.Level) string {
	switch level {
	case kit.LevelInfo:
		return "信息"
	case kit.LevelWarn:
		return "警告"
	case kit.LevelError:
		return "错误"
	}
	return level.String()
}

// duration 是毫秒数，命令行里写成 30m 这样。
type duration uint64

func (d duration) String() string {
	if d == 0 {
		return ""
	}
	return (time.Duration(d) * time.Millisecond).String()
}

func parseDuration(text string) (duration, error) {
	units := map[string]uint64{"s": 1000, "m": 60_000, "h": 3_600_000, "d": 86_400_000}
	if text != "" {
		last := len(text) - 1
		count, err := strconv.ParseUint(text[:last], 10, 64)
		if unit := units[text[last:]]; err == nil && unit > 0 && count <= (1<<64-1)/unit {
			return duration(count * unit), nil
		}
	}
	return 0, kit.Errorf("usage", "写成 45s、30m、2h 或 3d")
}

// optionValue 让命令行选项用自己的读法。
type optionValue[T fmt.Stringer] struct {
	into  *T
	parse func(string) (T, error)
}

func option[T fmt.Stringer](into *T, parse func(string) (T, error)) *optionValue[T] {
	return &optionValue[T]{into, parse}
}

func (o *optionValue[T]) String() string {
	if o.into == nil {
		return ""
	}
	return (*o.into).String()
}

func (o *optionValue[T]) Type() string { return "" }

func (o *optionValue[T]) Set(text string) (err error) {
	*o.into, err = o.parse(text)
	return err
}
