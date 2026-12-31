package main

import (
	"encoding/json/jsontext"
	"fmt"
	"strings"
)

// card start 认领成功后才拿完整计划和本次执行号。
type assignment struct {
	ID         string   `json:"id"`
	Revision   string   `json:"dispatch_revision"`
	Execution  string   `json:"execution"`
	Generation uint64   `json:"generation"`
	Dir        string   `json:"dir"`
	To         string   `json:"to"`
	Model      *string  `json:"model"`
	Effort     *string  `json:"effort"`
	Speed      *string  `json:"speed"`
	ResumeOnly bool     `json:"resume_only" kit:"optional"`
	Updated    bool     `json:"include_updated_plan" kit:"optional"`
	Goal       *string  `json:"goal"`
	DoneWhen   *string  `json:"done_when"`
	Plan       *string  `json:"plan"`
	Bounds     []string `json:"bounds"`
	Files      []string `json:"files"`
	Alters     []string `json:"alters"`
	Tests      []string `json:"tests"`
	Watch      *struct {
		Reason string `json:"reason"`
	} `json:"watch"`
	Handoff *struct {
		History jsontext.Value `json:"history"`
	} `json:"handoff"`
	Order *struct {
		Say *string `json:"say"`
	} `json:"order"`
	Follows *string `json:"follows"`
}

func (a *assignment) prompt(session, why string, verified *repair) string {
	goal := value(a.Goal)
	var follow string
	if verified != nil && verified.Handoff != nil {
		goal = verified.Handoff.Text
	} else if why != "" {
		follow = fmt.Sprintf("任务卡 %[1]s 还没完：%[2]s。\n接着做完，不要停下来提问。做不下去就运行 `aigit card stop %[1]s --blocked \"<原因>\"`。做完才运行 `aigit card done %[1]s --result \"<一句结果>\"`。", a.ID, why)
		if session != "" && !a.Updated {
			return follow
		}
		follow = "\n\n" + follow
	}
	var text strings.Builder
	fmt.Fprintf(&text, "你在做任务卡 %s。没有人在旁边看着，不要停下来提问，拿不准的自己定，写进结果里。\n\n目标：%s\n", a.ID, goal)
	if a.Watch != nil {
		fmt.Fprintf(&text, "触发原因：%s\n", a.Watch.Reason)
	}
	if a.DoneWhen != nil {
		fmt.Fprintf(&text, "怎样算做完：%s\n", *a.DoneWhen)
	}
	if a.Plan != nil {
		fmt.Fprintf(&text, "打算怎么做：%s\n", *a.Plan)
	}
	for _, list := range []struct {
		title string
		items []string
	}{
		{"边界，不能越过", a.Bounds}, {"预计改的文件", a.Files}, {"会改变的约定", a.Alters}, {"预期会变的测试", a.Tests},
	} {
		if len(list.items) > 0 {
			fmt.Fprintf(&text, "%s：\n- %s\n", list.title, strings.Join(list.items, "\n- "))
		}
	}
	if a.Handoff != nil && a.Handoff.History.Kind() == '[' && len(a.Handoff.History) > 2 {
		fmt.Fprintf(&text, "上一台机器交接的工作记录（改动已接入当前目录）\n%s\n", a.Handoff.History)
	}
	if a.Order != nil && a.Order.Say != nil {
		fmt.Fprintf(&text, "后来补充：%s\n", *a.Order.Say)
	}
	if a.Follows != nil {
		fmt.Fprintf(&text, "接着任务卡 %[1]s 做，先用 `aigit card show %[1]s` 看它。\n", *a.Follows)
	}
	fmt.Fprintf(&text, "\n这张卡已经是你当前的任务卡，不用另写。做不下去就运行 `aigit card stop %[1]s --blocked \"<原因>\"`。中途要等另一张卡就运行 `aigit card edit %[1]s --after <卡号>` 后退出。做完才运行 `aigit card done %[1]s --result \"<一句结果>\"`，走不通的路用 `--lesson` 写上，没做完或没验证的用 `--left` 写上。", a.ID)
	return text.String() + follow
}
