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
	Kept       bool     `json:"result_kept" kit:"optional"`
	Goal       *string  `json:"goal"`
	DoneWhen   *string  `json:"done_when"`
	Plan       *string  `json:"plan"`
	Bounds     []string `json:"bounds"`
	Files      []string `json:"files"`
	Alters     []string `json:"alters"`
	Tests      []string `json:"tests"`
	Parts      []struct {
		Name  string   `json:"name"`
		What  string   `json:"what"`
		State string   `json:"state"`
		Wait  []string `json:"waited_by"`
	} `json:"parts" kit:"optional"`
	Watch *struct {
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

func (a *assignment) prompt(session, why string, verified *guardReply) string {
	goal := value(a.Goal)
	var follow string
	if verified != nil && verified.Handoff != nil {
		goal = verified.Handoff.Text
	} else if why != "" {
		follow = fmt.Sprintf("任务卡 %[1]s 还没完：%[2]s。\n接着做完，不要停下来提问。做不下去就运行 `aigit card stop %[1]s --blocked \"<原因>\"`。做完才运行 `aigit card done %[1]s --result \"<一句结果>\"`。", a.ID, why)
		if session != "" && !a.Updated && a.Kept {
			return fmt.Sprintf("任务卡 %[1]s 的结果已经写好，只差收尾：%[2]s。\n处理好就结束，不要停下来提问，也不用重写结果。结果因此变了才重新运行 `aigit card done %[1]s --result \"<一句结果>\"`。做不下去就运行 `aigit card stop %[1]s --blocked \"<原因>\"`。", a.ID, why) + a.partsLeft()
		}
		if session != "" && !a.Updated {
			return follow + a.partsLeft()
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
		{"边界，不能越过", a.Bounds}, {"预计改的文件（开工前的估计，需要就照常改别的）", a.Files}, {"会改变的约定", a.Alters}, {"预期会变的测试", a.Tests},
	} {
		if len(list.items) > 0 {
			fmt.Fprintf(&text, "%s：\n- %s\n", list.title, strings.Join(list.items, "\n- "))
		}
	}
	text.WriteString(a.partsText())
	if a.Handoff != nil && a.Handoff.History.Kind() == '[' && len(a.Handoff.History) > 2 {
		fmt.Fprintf(&text, "上一台机器交接的工作记录（改动已接入当前目录）\n%s\n", a.Handoff.History)
	}
	if a.Order != nil && a.Order.Say != nil {
		fmt.Fprintf(&text, "后来补充：%s\n", *a.Order.Say)
	}
	if a.Follows != nil {
		fmt.Fprintf(&text, "接着任务卡 %[1]s 做，先用 `aigit card show %[1]s` 看它。\n", *a.Follows)
	}
	fmt.Fprintf(&text, "\n这张卡已经是你当前的任务卡，不用另写。做不下去就运行 `aigit card stop %[1]s --blocked \"<原因>\"`。做完才运行 `aigit card done %[1]s --result \"<一句结果>\"`，走不通的路用 `--lesson` 写上，没做完或没验证的用 `--left` 写上。", a.ID)
	return text.String() + follow
}

func (a *assignment) partsText() string {
	if len(a.Parts) == 0 {
		return ""
	}
	var text strings.Builder
	text.WriteString("这件事分成几个模块，按你觉得合适的顺序做：\n")
	for _, p := range a.Parts {
		fmt.Fprintf(&text, "- %s", p.Name)
		if p.What != "" {
			fmt.Fprintf(&text, "：%s", p.What)
		}
		if p.State != "open" {
			text.WriteString("（已标记做完）")
		} else if len(p.Wait) > 0 {
			text.WriteString("（有别的任务在等，方便的话先做）")
		}
		text.WriteString("\n")
	}
	fmt.Fprintf(&text, "每做完一个模块就运行 `aigit card done %s --part <模块名>`，它会直接落地，然后接着做下一个。标记后发现还要改就照常改。\n", a.ID)
	return text.String()
}

func (a *assignment) partsLeft() string {
	var names []string
	for _, p := range a.Parts {
		if p.State == "open" {
			names = append(names, p.Name)
		}
	}
	if len(names) == 0 {
		return ""
	}
	return fmt.Sprintf("\n还没标记做完的模块：%s。每做完一个运行 `aigit card done %s --part <模块名>`。", strings.Join(names, "、"), a.ID)
}
