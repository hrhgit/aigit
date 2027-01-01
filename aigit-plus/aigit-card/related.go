package main

import (
	"cmp"
	"fmt"
	"slices"
	"strings"
)

type related struct {
	ID       string  `json:"id"`
	Agent    *string `json:"agent"`
	Dir      string  `json:"dir"`
	Title    *string `json:"title,omitzero"`
	Goal     *string `json:"goal"`
	Auto     bool    `json:"auto"`
	Machine  *string `json:"machine"`
	Last     int64   `json:"last"`
	Why      string  `json:"why"`
	File     *string `json:"file"`
	Text     *string `json:"text"`
	priority int
	at       int64
}

func oneLine(s string) string { return strings.Join(strings.Fields(s), " ") }
func location(id *string) string {
	if id == nil {
		return ""
	}
	return " 在 " + short(*id) + " 上"
}

func headline(p plan, auto bool) string {
	s := p.headline()
	if s == "" {
		s = "原话未知"
	}
	if auto {
		s = "自动 " + s
	}
	return s
}

func (r related) display() string {
	author := *first(r.Agent, ptr("会话未知（"+r.Dir+"）"))
	why := "文件重合 " + value(r.File)
	if r.Why == "alters" {
		why = "约定变化 " + value(r.Text)
	} else if r.Why == "lesson" {
		why = value(r.File) + " 的教训 " + value(r.Text)
	}
	return oneLine(fmt.Sprintf("%s %s %s · %s%s", r.ID, author, headline(plan{Title: r.Title, Goal: r.Goal}, r.Auto), why, location(r.Machine)))
}

func overlap(a, b []string) *string {
	for _, x := range a {
		for _, y := range b {
			if x == y || strings.HasSuffix(x, "/") && strings.HasPrefix(y, x) || strings.HasSuffix(y, "/") && strings.HasPrefix(x, y) {
				return &y
			}
		}
	}
	return nil
}

func module(path string) string {
	parts := strings.SplitN(strings.TrimRight(path, "/"), "/", 3)
	return strings.Join(parts[:min(2, len(parts))], "/")
}

func relation(current, c *card) *related {
	if c.ID == current.ID && equal(c.machine, current.machine) || c.away() {
		return nil
	}
	row := &related{ID: c.ID, Agent: c.Agent, Dir: c.Dir, Title: c.Title, Goal: c.Goal, Auto: c.Auto, Machine: c.machine, Last: c.last, at: *first(c.End, &c.Start), Why: "files"}
	a := slices.Concat(current.Files, current.actual)
	if c.State != active {
		if len(c.Lessons) == 0 {
			return nil
		}
		row.File = overlap(a, c.actual)
		if row.File == nil {
			return nil
		}
		row.Text = &c.Lessons[0]
		row.Why = "lesson"
		row.priority = 2
		return row
	}
	if !c.fresh() || c.machine == nil && current.machine == nil && (c.owns(current.Agent, current.Dir) || current.owns(c.Agent, c.Dir)) {
		return nil
	}
	b := slices.Concat(c.Files, c.actual)
	row.File = overlap(a, b)
	if row.File != nil {
		return row
	}
	if len(c.Alters) > 0 {
		row.Text = &c.Alters[0]
	} else if len(c.Tests) > 0 {
		row.Text = &c.Tests[0]
	} else {
		return nil
	}
	row.Why = "alters"
	row.priority = 3
	for _, x := range a {
		for _, y := range b {
			if module(x) == module(y) {
				row.priority = 1
				return row
			}
		}
	}
	return row
}

func (cs *cards) related(c *card, all bool) ([]*related, int) {
	var rows []*related
	total := 0
	for _, other := range cs.items {
		if row := relation(c, other); row != nil {
			total++
			if all || row.priority < 3 {
				rows = append(rows, row)
			}
		}
	}
	slices.SortStableFunc(rows, func(a, b *related) int { return cmp.Or(cmp.Compare(a.priority, b.priority), cmp.Compare(b.at, a.at)) })
	if !all && len(rows) > 3 {
		rows = rows[:3]
	}
	return rows, total - len(rows)
}

func (cs *cards) describe(c *card, all bool, answer object, lines []string) []string {
	rows, more := cs.related(c, all)
	answer["related"] = rows
	answer["more"] = more
	for _, row := range rows {
		lines = append(lines, row.display())
	}
	if more > 0 {
		lines = append(lines, fmt.Sprintf("另有 %d 张，查看用 aigit card ls --related %s", more, c.ID))
	}
	return lines
}
