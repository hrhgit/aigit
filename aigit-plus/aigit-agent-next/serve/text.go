package serve

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/message"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/store"
)

// 给人看的写法。

func clock(ms int64) string { return time.UnixMilli(ms).Format("01-02 15:04:05") }

func sessionsText(data jsontext.Value) string {
	var got struct {
		Sessions []SessionView `json:"sessions"`
	}
	_ = json.Unmarshal(data, &got)
	if len(got.Sessions) == 0 {
		return "没有会话"
	}
	var b strings.Builder
	for _, s := range got.Sessions {
		fmt.Fprintf(&b, "%s  %s  %s  %s", s.Session, s.Phase, clock(s.Last), s.Dir)
		if n := len(s.Tools) + len(s.Tasks) + len(s.Actors); n > 0 {
			fmt.Fprintf(&b, "  没结束的 %d 件", n)
		}
		b.WriteByte('\n')
	}
	return strings.TrimSpace(b.String())
}

func whyText(data jsontext.Value) string {
	var got struct {
		Events []struct {
			Event struct {
				Seq           uint64
				Type, Session string
				At            int64
				Cause         *string
				Late          bool
			} `json:"event"`
			Said    []message.Message `json:"said"`
			Answers []store.Answer    `json:"answers"`
			Result  *store.Result     `json:"result"`
		} `json:"events"`
	}
	_ = json.Unmarshal(data, &got, json.MatchCaseInsensitiveNames(true))
	if len(got.Events) == 0 {
		return "没有谁插过手"
	}
	var b strings.Builder
	for _, w := range got.Events {
		fmt.Fprintf(&b, "%d  %s  %s  %s", w.Event.Seq, clock(w.Event.At), w.Event.Type, w.Event.Session)
		if w.Event.Cause != nil {
			fmt.Fprintf(&b, "  由 %s 引起", *w.Event.Cause)
		}
		b.WriteByte('\n')
		switch {
		case len(w.Answers) > 0:
		case w.Event.Late:
			b.WriteString("  迟到的，没有问谁\n")
		default:
			b.WriteString("  没有谁在听\n")
		}
		for _, a := range w.Answers {
			by := a.By
			if a.Where != "" {
				by += "（" + a.Where + "）"
			}
			fmt.Fprintf(&b, "  %s  %d 毫秒  %s\n", by, a.TookMS, replyText(a.Reply, a.Error))
		}
		if w.Result != nil {
			fmt.Fprintf(&b, "  结果：%s\n", replyText(w.Result.Reply, strings.Join(w.Result.Notes, "；")))
		}
		for _, m := range w.Said {
			fmt.Fprintf(&b, "  还带上了 %s 的话：%s\n", m.From, m.Text)
		}
	}
	return strings.TrimSpace(b.String())
}

func replyText(r store.Reply, problem string) string {
	var parts []string
	for _, p := range []struct{ name, text string }{{"拦下", r.Deny}, {"附话", r.Text}, {"接着做", r.Continue}, {"没成", problem}} {
		if p.text != "" {
			parts = append(parts, p.name+"："+p.text)
		}
	}
	if r.Drop != "" {
		parts = append(parts, "不送了："+r.Drop)
	}
	if len(r.Rewrite) > 0 {
		line, _ := json.Marshal(r.Rewrite, json.Deterministic(true))
		parts = append(parts, "改写："+string(line))
	}
	if len(parts) == 0 {
		return "没意见"
	}
	return strings.Join(parts, "，")
}

func statusText(data jsontext.Value) string {
	var st Status
	_ = json.Unmarshal(data, &st)
	text := "底座没在跑，有 hook 或命令要用时自动启动"
	if st.Running {
		text = fmt.Sprintf("底座在跑，进程 %d，版本 %s，从 %s 起", st.PID, st.Version, clock(st.Started))
	}
	if len(st.Crashes) == 0 {
		text += "\n最近一天没有崩溃"
	}
	for _, g := range st.Crashes {
		text += fmt.Sprintf("\n崩溃 %d 次，最近 %s：%s", g.Times, clock(g.Last),
			crash.Crash{Kind: g.Kind, Plugin: g.Plugin, Where: g.Where, Error: g.Error}.Text())
		if g.Passed > 0 {
			text += fmt.Sprintf("，%d 次 hook 没等到回答就放行", g.Passed)
		}
	}
	if len(st.Plugins) > 0 {
		text += "\n在听的插件：" + strings.Join(st.Plugins, "、")
	}
	for _, p := range st.Problems {
		text += "\n登记写错了：" + p
	}
	for _, p := range st.Rules {
		text += "\n" + p
	}
	for _, h := range st.Messages {
		text += "\n" + h.text()
	}
	return text
}

func decodeMessages(data jsontext.Value) (all []message.Message) {
	var got struct {
		Messages []message.Message `json:"messages"`
	}
	_ = json.Unmarshal(data, &got)
	return got.Messages
}

func saidText(data jsontext.Value) string {
	all := decodeMessages(data)
	if len(all) == 0 {
		return "没有对得上的会话或消息"
	}
	var lines []string
	for _, m := range all {
		lines = append(lines, messageLine(m))
	}
	return strings.Join(lines, "\n")
}

func messageLine(m message.Message) string {
	line := fmt.Sprintf("%s  %s  给 %s", m.ID, m.State, m.To)
	if m.Reason != nil {
		line += "  " + *m.Reason
	}
	if m.Detail != "" {
		line += "  " + m.Detail
	}
	return line
}

func messagesText(data jsontext.Value) string {
	all := decodeMessages(data)
	if len(all) == 0 {
		return "没有没送完的话"
	}
	var b strings.Builder
	for _, m := range all {
		fmt.Fprintf(&b, "%s  %s 说的  %s\n%s\n\n", messageLine(m), m.From, clock(m.At), m.Text)
	}
	return strings.TrimSpace(b.String())
}

func hostsText(data jsontext.Value) string {
	var got struct {
		Hosts []HostView `json:"hosts"`
	}
	_ = json.Unmarshal(data, &got)
	var b strings.Builder
	for _, h := range got.Hosts {
		fmt.Fprintf(&b, "%s  %s\n", h.Name, strings.Join(h.Can, "、"))
	}
	return strings.TrimSpace(b.String())
}

func crashesText(data jsontext.Value) string {
	var got struct {
		Crashes []crash.Crash `json:"crashes"`
	}
	_ = json.Unmarshal(data, &got)
	if len(got.Crashes) == 0 {
		return "没有崩溃"
	}
	var b strings.Builder
	for _, c := range got.Crashes {
		fmt.Fprintf(&b, "%s  %s\n", clock(c.At), c.Text())
		for _, h := range c.Hooks {
			how := fmt.Sprintf("断了 %d 毫秒后接上", h.LostMS)
			if h.Passed {
				how = "没等到回答就放行"
			}
			if len(h.Skipped) > 0 {
				how += "，没起作用的：" + strings.Join(h.Skipped, "、")
			}
			fmt.Fprintf(&b, "  %s  %s  %s\n", h.Name, h.Session, how)
		}
	}
	return strings.TrimSpace(b.String())
}

func rulesText(data jsontext.Value) string {
	var got struct {
		Rules    []RuleView `json:"rules"`
		Problems []string   `json:"problems"`
		*Trial
	}
	_ = json.Unmarshal(data, &got)
	if got.Trial != nil {
		return got.text()
	}
	if len(got.Rules)+len(got.Problems) == 0 {
		return "没有规则。自己用的放 .git/aigit/rules/，大家共用的放 .aigit/rules/"
	}
	var b strings.Builder
	for _, v := range got.Rules {
		fmt.Fprintf(&b, "%s  %s\n", v.Name, v.Where)
		if v.Match.Kind() == '{' {
			how := "在听"
			if v.Answer {
				how = "要回答"
			}
			fmt.Fprintf(&b, "  %s %s\n", how, v.Match)
		}
		switch v.State {
		case "off":
			b.WriteString("  在这台机器上停用了\n")
		case "stopped":
			fmt.Fprintf(&b, "  停用了：%s\n", v.Why)
		case "broken":
			fmt.Fprintf(&b, "  写错了：%s\n", v.Why)
		}
		if v.Fired > 0 {
			fmt.Fprintf(&b, "  触发 %d 次，最近 %s\n", v.Times, clock(v.Fired))
		}
		if v.Failed > 0 {
			fmt.Fprintf(&b, "  最近出错 %s：%s\n", clock(v.Failed), v.Error)
		}
	}
	for _, p := range got.Problems {
		b.WriteString(p + "\n")
	}
	return strings.TrimSpace(b.String())
}

func (t *Trial) text() string {
	var b strings.Builder
	quiet := 0
	for _, r := range t.Runs {
		if r.Reply.Empty() && !r.Reply.Keep && r.Reply.Drop == "" && r.Error == "" && len(r.Would)+len(r.Log) == 0 {
			quiet++
			continue
		}
		fmt.Fprintf(&b, "%d  %s  %s  %s\n  %s（%s）  %s\n", r.Seq, clock(r.At), r.Type, r.Session, r.Rule, r.Where, replyText(r.Reply, r.Error))
		for _, w := range r.Would {
			fmt.Fprintf(&b, "  会 %s %s\n", w.Op, w.Args)
		}
		for _, line := range r.Log {
			fmt.Fprintf(&b, "  日志：%s\n", line)
		}
	}
	fmt.Fprintf(&b, "%s 有 %d 条规则，看了 %d 条事件，触发 %d 次，其中 %d 次什么也没做。都没有真做", t.File, t.Listens, t.Events, len(t.Runs), quiet)
	if t.Cut {
		b.WriteString("。时间到了，没看完")
	}
	return b.String()
}
