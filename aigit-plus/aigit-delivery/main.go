package main

import (
	"errors"
	"fmt"
	"os"
	"slices"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const about = "保存 AIGit 送话前后的 AI 文字"

func main() {
	collect := collector{}
	defer collect.close()
	if slices.Contains([]string{"agent-serve", "install", "uninstall", "settings", "status"}, kit.FirstCommand("--session", "--last")) {
		plugin := kit.PeerPlugin[deliveryEvent]{
			Name: "delivery", About: about,
			Listen: `{"v":1,"match":{"type":["message.delivered","hook.replied","turn.end","session.idle","session.end"]}}`,
			Handle: collect.receive,
		}
		plugin.Main()
		return
	}

	app := kit.Start("aigit-delivery", "aigit delivery list|show [选项]", about)
	defer app.Recover()
	session := app.Flags.String("session", "", "只看这个宿主/会话")
	last := app.Flags.Int("last", 20, "列出最近几次送话")
	cmd, args := app.Command(map[string]string{"list": "列出送话采样", "show": "查看一次送话前后的 AI 文字"})
	if cmd == "" {
		cmd = "list"
	}
	if cmd == "show" && len(args) != 1 {
		app.Misused("用 aigit delivery show <编号> 查看一次送话")
	}
	if cmd == "list" && (len(args) != 0 || *last <= 0) {
		app.Misused("用 aigit delivery list [--session <会话>] [--last <条数>]")
	}
	dir, err := app.Dir()
	if err != nil {
		app.Fail(err)
	}
	g, err := kit.Discover(dir)
	if err != nil {
		app.Fail(err)
	}
	db, err := openArchive(g.CommonDir, "ro")
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		app.Fail(err)
	}
	if db != nil {
		defer func() { _ = db.Close() }()
	}
	if cmd == "show" {
		if db == nil {
			app.Fail(kit.Errorf("not_found", "还没有送话采样"))
		}
		row, err := db.find(args[0])
		if err != nil {
			app.Fail(err)
		}
		if row == nil {
			app.Fail(kit.Errorf("not_found", "没有采样 %s", args[0]))
		}
		app.Say(map[string]any{"ok": true, "delivery": row}, row.display())
		return
	}
	items := []summary{}
	if db != nil {
		items, err = db.list(*session, *last)
		if err != nil {
			app.Fail(err)
		}
	}
	lines := make([]string, 0, len(items))
	for _, row := range items {
		lines = append(lines, row.display())
	}
	if len(lines) == 0 {
		lines = append(lines, "还没有送话采样")
	}
	app.Say(map[string]any{"ok": true, "deliveries": items}, strings.Join(lines, "\n"))
}

func (s summary) display() string {
	return fmt.Sprintf("%s  %s  %s  %s/%s  前 %d 条 · 后 %d 条  %s",
		s.ID, time.UnixMilli(s.At).Format(time.DateTime), s.Session, s.From, s.Via, s.BeforeCount, s.AfterCount,
		map[string]string{collecting: "收集中", complete: "已齐", short: "会话已结束", unavailable: "记录不可读"}[s.Status])
}

func (r record) display() string {
	var text strings.Builder
	text.WriteString(r.summary.display())
	if r.Message != nil {
		fmt.Fprintf(&text, "\n\n送话正文\n%s", r.Message.Text)
	}
	for _, seq := range r.Triggers {
		fmt.Fprintf(&text, "\n附话来源  aigit agent why %d", seq)
	}
	if r.Problem != nil {
		fmt.Fprintf(&text, "\n%s", r.Problem.Message)
	}
	if r.AnchorAt == nil && r.Problem == nil {
		if r.Status == short {
			text.WriteString("\n会话结束时，记录里还没有收到这句话的位置")
		} else {
			text.WriteString("\n等宿主写下收到这句话的位置")
		}
	}
	section := func(label string, entries []output) {
		fmt.Fprintf(&text, "\n\n%s\n", label)
		for _, item := range entries {
			fmt.Fprintf(&text, "\n%s\n%s\n", time.UnixMilli(item.At).Format(time.TimeOnly), item.Text)
		}
		if len(entries) == 0 {
			text.WriteString("暂空")
		}
	}
	section("送话前", r.Before)
	section("送话后", r.After)
	return strings.TrimSpace(text.String())
}
