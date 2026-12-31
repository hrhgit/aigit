package main

import (
	"cmp"
	"fmt"
)

func option(label, effect string) object { return object{"label": label, "effect": effect} }

func (r *raw) decisions(alarms []object, main object) []object {
	var out []object
	add := func(kind, title string, detail, since any, options ...object) {
		out = append(out, object{"kind": kind, "title": title, "detail": detail, "since": since, "options": options})
	}
	for _, a := range alarms {
		if a["kind"] == "session_ended" {
			add("session_ended", cmp.Or(str(a["dir"]), "?")+" 的会话结束了，还有没办完的事", a["text"], a["since"],
				option("开一个会话接着做", "话和没落地的修改都还在，新会话改到有关的文件时会看到"),
				option("丢掉这些修改（aigit abandon）", "主干没有的内容先留备份再丢，改动关掉"),
				option("先不管", "一直挂在这个目录上，报警不会消失"))
		}
	}
	for _, e := range rows(main["queue"]) {
		if e["state"] == "waiting" {
			title, ok := obj(e["change"])["title"].(string)
			if !ok {
				title = str(e["message"])
			}
			add("waiting", fmt.Sprintf("落地请求 %v 在等：%s", e["entry"], title), e["detail"], e["updated"],
				option("等着", "等的那件事办完，插件会让它重问"),
				option("重问一次（aigit queue retry）", "撤掉“还要等”的结论，让检查程序重新看一次"),
				option("取消（aigit queue cancel）", "这次不落了，改动照旧开着"))
		}
	}
	for _, f := range rows(obj(main["tests"])["failures"]) {
		culprit := obj(f["culprit_landing"])
		if f["state"] == "flaky" || culprit["fixer"] != nil {
			continue
		}
		what := "还没找到是哪次落地"
		if commit := clip(str(culprit["commit"]), 8); commit != "" {
			if culprit["external"] == true {
				what = "坏在非落地提交 " + commit
			} else {
				what = "坏在 " + commit + "，那个改动已经没人在做"
			}
		}
		add("tests_failing", "主干的测试 "+cmp.Or(str(f["block"]), "?")+" 坏了，"+what, "连续 "+encode(f["subsequent_failures"])+" 次没修好", f["updated_at"],
			option("派一个人修", "在一个目录里修好后落地，测试过了报警自己消失"),
			option("撤回那次落地（aigit revert）", "主干加一个撤回提交，各工作目录照常跟随主干"),
			option("先不管", "后面的落地照常进主干，测试一直是坏的"))
	}
	for _, c := range r.open {
		if d := obj(c["dir"]); d["gone"] == true {
			label, ok := c["title"].(string)
			if !ok {
				label = clip(str(c["id"]), 8)
			}
			add("dir_gone", "改动 "+label+" 的目录没了", d["path"], obj(c["latest"])["created"],
				option("关掉（aigit close）", "不再和别人算冲突，记过的版本还在"),
				option("落地它最新的一版", "在一个目录里取回这一版再 aigit land"),
				option("先留着", "它照样和别的改动算冲突"))
		}
	}
	return out
}
