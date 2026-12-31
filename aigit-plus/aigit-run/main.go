// aigit-run 让耗资源的命令排队执行：机器忙时谁先跑，跑的时候占好目录、分好 CPU、收拾干净。
// 它不知道命令在做什么，也不判断结果。见 docs/plus/run.md。
package main

import (
	"os"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 自己出的错用这个退出码，和命令失败常见的 1 分开。
const notRun = 2

func main() {
	app := kit.Start("aigit-run", "aigit run [选项] -- <命令> [参数]...\n      aigit run jobs [--recent <条数>] [--json]",
		"排队运行一条耗资源的命令，输出和退出码原样返回。jobs 看正在跑、在等和最近结束的")
	defer app.Recover()
	source := app.Flags.String("as", "", "在 jobs 里显示的`来源`，给调用它的插件用")
	needs := app.Flags.StringArray("needs", nil, "跑的时候要独占的东西，写一个`名字`，可重复")
	full := app.Flags.String("full", "", "要求照原样跑，不让别的插件改命令，写明`理由`")
	recent := app.Flags.Uint("recent", 0, "jobs 同时列出最近结束的多少`条数`")
	args := app.Parse()

	switch at := app.Flags.ArgsLenAtDash(); {
	case at < 0 && len(args) == 1 && args[0] == "jobs":
		for _, name := range []string{"as", "needs", "full"} {
			if app.Flags.Changed(name) {
				app.Misused("--%s 不能和 jobs 一起用", name)
			}
		}
		var count *uint
		if app.Flags.Changed("recent") {
			count = recent
		}
		answer, err := look(count)
		if err != nil {
			app.Fail(err)
		}
		app.Say(answer, answer.text())
	case at == 1 && args[0] == kit.LaunchCommand:
		code, err := kit.LaunchOwned(args[1:])
		if err != nil {
			app.FailWith(notRun, err)
		}
		os.Exit(code)
	case at == 0 && len(args) > 0:
		if app.Flags.Changed("recent") {
			app.Misused("--recent 只用于 jobs")
		}
		r := &run{argv: args, source: "run", json: app.JSON}
		if app.Flags.Changed("as") {
			r.source, r.byPlugin = *source, true
		}
		if app.Flags.Changed("full") {
			r.full = full
		}
		for _, name := range append([]string{r.source}, *needs...) {
			if name == "" {
				app.Misused("--as 和 --needs 要写名字")
			}
		}
		r.needs = *needs
		code, err := r.start(app)
		if err != nil {
			app.FailWith(notRun, err)
		}
		os.Exit(code)
	default:
		app.Misused("要运行的命令写在 -- 后面，如 aigit run -- cargo build。看队列用 aigit run jobs")
	}
}
