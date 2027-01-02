package main

import (
	"fmt"
	"github.com/spf13/pflag"
	"io"
	"os"
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func main() {
	app := kit.Start("aigit-sample", "aigit sample record|history|compare [选项]", "记录采样，查历史，对比各轮中位数。用 aigit sample record --help 查看写法")
	defer app.Recover()
	if err := run(app); err != nil {
		app.Fail(err)
	}
}

func run(app *kit.App) error {
	var in input
	var f filter
	var stdin bool
	flags := app.Flags
	flags.StringVar(&in.Object, "object", "", "采集对象")
	flags.StringVar(&in.Scene, "scene", "", "场景名")
	flags.StringVar(&in.Goal, "goal", "", "首次采样的目标，后续可省略")
	flags.StringVar(&in.At, "at", "", "带时区的采集时间，默认现在")
	flags.StringVar(&in.Commit, "commit", "", "被测提交，默认 HEAD")
	conditions := flags.StringArray("condition", nil, "场景条件 名称=值，可重复")
	metrics := flags.StringArray("metric", nil, "指标 名称:单位=读数,读数，可重复")
	docs := flags.StringArray("doc", nil, "场景文档 路径#章节，可重复，history 按路径查")
	reports := flags.StringArray("report", nil, "本次报告 路径#章节，可重复")
	flags.BoolVar(&stdin, "stdin", false, "record 从标准输入读一条 JSON")
	flags.BoolVar(&f.all, "all", false, "history 查询本机所有仓库")
	flags.StringVar(&f.machine, "machine", "", "history 按机器名查")
	flags.StringVar(&f.since, "since", "", "history 起始时间，含当天时刻")
	flags.StringVar(&f.until, "until", "", "history 截止时间，不含该时刻")
	flags.IntVar(&f.limit, "limit", 0, "history 最多列出多少条，默认全部")
	args := app.Parse()
	if len(args) == 0 {
		return kit.Errorf("usage", "请指定 record、history 或 compare")
	}
	cmd := args[0]
	allowed := map[string]string{"record": "object scene goal at commit condition metric doc report stdin", "history": "all object scene machine since until limit doc", "compare": "", "install": "", "uninstall": "", "settings": "", "status": "", "multi-facts": ""}
	valid, ok := allowed[cmd]
	if !ok {
		return kit.Errorf("usage", "未知命令 %s", cmd)
	}
	var invalid string
	flags.Visit(func(flag *pflag.Flag) {
		if !strings.Contains(" C json "+valid+" ", " "+flag.Name+" ") {
			invalid = flag.Name
		}
	})
	if invalid != "" {
		return kit.Errorf("usage", "%s 不支持 --%s", cmd, invalid)
	}
	if cmd == "settings" {
		app.SaySettings(kit.Enabled("sample", true, "采样记录"), kit.SharedFact("sample", true, "共享采样记录"), kit.SharedRefresh("sample", "60", "隔多少秒整理一次采样记录"))
		return nil
	}
	if cmd != "compare" && len(args) != 1 {
		return kit.Errorf("usage", "多余参数 %s", args[1])
	}
	if cmd == "history" && f.all {
		return list(app, f, in, *docs, "")
	}
	dir, err := app.Dir()
	if err != nil {
		return err
	}
	g, err := kit.DiscoverLocal(dir)
	if err != nil {
		return err
	}
	switch cmd {
	case "install", "uninstall", "status":
		return registration(g, app, cmd)
	case "multi-facts":
		return serve(g, app)
	case "record":
		if stdin {
			if flags.NFlag() > 1+boolInt(flags.Changed("json"))+boolInt(flags.Changed("C")) {
				return kit.Errorf("usage", "--stdin 请单独使用")
			}
			raw, err := io.ReadAll(os.Stdin)
			if err != nil {
				return err
			}
			if err = kit.Decode(raw, &in); err != nil {
				return err
			}
		} else if err = in.parse(*conditions, *metrics, *docs, *reports); err != nil {
			return err
		}
		s, err := record(g, in)
		if err != nil {
			return err
		}
		app.Say(map[string]any{"ok": true, "id": s.ID, "sample": s}, "已记录 "+s.ID+"  "+s.Object+" / "+s.Scene+"  "+s.At)
	case "history":
		return list(app, f, in, *docs, database(g))
	case "compare":
		result, line, err := compare(database(g), args[1:])
		if err != nil {
			return err
		}
		app.Say(result, line)
	default:
		return kit.Errorf("usage", "未知命令 %s", cmd)
	}
	return nil
}

func boolInt(b bool) int {
	if b {
		return 1
	}
	return 0
}

func list(app *kit.App, f filter, in input, docs []string, file string) error {
	if len(docs) > 1 || f.limit < 0 {
		return kit.Errorf("usage", "请给出一个文档路径和非负条数")
	}
	if len(docs) == 1 {
		f.doc = docs[0]
	}
	f.object, f.scene = in.Object, in.Scene
	items, err := f.history(file)
	if err != nil {
		return err
	}
	lines := []string{}
	for _, s := range items {
		lines = append(lines, fmt.Sprintf("%s  %s  %s  %s / %s  %s  %s", s.ID, s.At, s.Machine, s.Object, s.Scene, s.Commit[:8], s.Repository))
		names := make([]string, 0, len(s.Metrics))
		for name := range s.Metrics {
			names = append(names, name)
		}
		slices.Sort(names)
		for _, name := range names {
			m := s.Metrics[name]
			lines = append(lines, fmt.Sprintf("  %s  %g %s（%d 轮中位数）", name, median(m.Values), m.Unit, len(m.Values)))
		}
	}
	if len(lines) == 0 {
		lines = append(lines, "没有符合条件的采样")
	}
	app.Say(map[string]any{"ok": true, "samples": items}, strings.Join(lines, "\n"))
	return nil
}

func documents(values []string) []document {
	var docs []document
	for _, value := range values {
		path, section, _ := strings.Cut(value, "#")
		docs = append(docs, document{Path: path, Section: section})
	}
	return docs
}

func (in *input) parse(conditions, metrics, docs, reports []string) error {
	in.Docs, in.Reports = documents(docs), documents(reports)
	if len(conditions) > 0 {
		in.Conditions = map[string]string{}
	}
	for _, c := range conditions {
		key, value, ok := strings.Cut(c, "=")
		if !ok || key == "" {
			return kit.Errorf("condition", "条件请写成 名称=值")
		}
		if _, exists := in.Conditions[key]; exists {
			return kit.Errorf("condition", "重复条件 %s", key)
		}
		in.Conditions[key] = value
	}
	in.Metrics = map[string]metric{}
	for _, item := range metrics {
		key, raw, ok := strings.Cut(item, "=")
		name, unit, hasUnit := strings.Cut(key, ":")
		if !ok || !hasUnit {
			return kit.Errorf("metric", "指标请写成 名称:单位=读数,读数")
		}
		if _, exists := in.Metrics[name]; exists {
			return kit.Errorf("metric", "重复指标 %s", name)
		}
		m := metric{Unit: unit}
		for _, v := range strings.Split(raw, ",") {
			value, err := strconv.ParseFloat(v, 64)
			if err != nil {
				return kit.Errorf("metric", "读数无效 %s", v)
			}
			m.Values = append(m.Values, value)
		}
		in.Metrics[name] = m
	}
	return nil
}

func registration(g *kit.Git, app *kit.App, cmd string) error {
	keys := []kit.ConfigEntry{{Key: "aigit-multi.fact.sample", Value: "v1:both"}, {Key: "aigit-multi.factRefresh.sample", Value: "60"}}
	managed, err := g.Managed()
	if err != nil {
		return err
	}
	if cmd == "status" {
		if managed {
			mode, err := g.Config(keys[0].Key)
			if err != nil {
				return err
			}
			if mode != nil {
				keys[0].Value = *mode
			}
			refresh, err := g.Config(keys[1].Key)
			if err != nil {
				return err
			}
			if refresh != nil {
				keys[1].Value = *refresh
			}
			if mode != nil && *mode == "off" {
				keys = keys[:1]
			}
		}
		reg, err := g.CheckPoints("sample", nil, "aigit sample install", keys...)
		if err != nil {
			return err
		}
		app.Say(map[string]any{"ok": true, "installed": reg.Complete, "registration": reg}, reg.Text())
		return nil
	}
	if managed && cmd == "uninstall" {
		mode, err := g.Config(keys[0].Key)
		if err != nil {
			return err
		}
		if mode != nil && *mode != "off" {
			return kit.Errorf("managed", "请用 aigit settings off sample 关闭采样共享")
		}
	}
	if !managed {
		for _, key := range keys {
			if cmd == "install" {
				current, err := g.Config(key.Key)
				if err != nil {
					return err
				}
				if current != nil {
					continue
				}
				err = g.SetConfig(key.Key, key.Value)
			} else {
				_, err = g.UnsetLocalConfig(key.Key)
			}
			if err != nil {
				return err
			}
		}
	}
	app.Say(map[string]any{"ok": true, "installed": cmd == "install", "changed": !managed}, "采样设置已处理")
	return nil
}
