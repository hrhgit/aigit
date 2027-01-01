package main

import (
	"cmp"
	"encoding/json/jsontext"
	"fmt"
	"os"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type object map[string]jsontext.Value

func (d *dispatch) sentCards(all, fromCard bool) ([]jsontext.Value, error) {
	var result struct {
		Sent *[]jsontext.Value `json:"sent"`
	}
	if fromCard {
		var raw jsontext.Value
		if err := input(&raw); err != nil {
			return nil, err
		}
		if err := kit.Checked(raw, &result, "aigit card status"); err != nil {
			return nil, err
		}
	} else {
		args := []string{"card", "status", "--json"}
		if all {
			args = append(args, "--all-machines")
		}
		if err := command(d.cwd, &result, args...); err != nil {
			return nil, err
		}
	}
	if result.Sent == nil {
		return nil, kit.Errorf("protocol", "任务卡状态缺少 sent 列表")
	}
	return *result.Sent, nil
}

type cardStatus struct {
	ID        *string  `json:"id"`
	State     *string  `json:"state"`
	Worker    *string  `json:"worker_machine"`
	Running   *bool    `json:"running"`
	Confirmed *bool    `json:"confirmed"`
	Title     *string  `json:"title" kit:"optional"`
	Goal      *string  `json:"goal"`
	To        *string  `json:"to"`
	Wait      *waiting `json:"wait"`
	Hint      *string  `json:"wait_hint"`
}

func (s cardStatus) line() string {
	desc := "中断了，会自动续上"
	switch {
	case s.Confirmed != nil && !*s.Confirmed:
		desc = "等对方确认"
	case value(s.State) == "waiting":
		desc = "等待"
	case kit.Says(s.Running):
		desc = "在跑"
	case value(s.State) == "paused":
		desc = "停着"
	case s.Running == nil:
		desc = "尚未上报是否在跑"
	}
	name, _, _ := strings.Cut(strings.TrimSpace(cmp.Or(value(s.Title), value(s.Goal))), "\n")
	line := fmt.Sprintf("%s %s %s %s", *s.ID, desc, value(s.To), strings.TrimSuffix(name, "\r"))
	if s.Worker != nil {
		id := []rune(*s.Worker)
		line += " 在 " + string(id[:min(8, len(id))]) + " 上"
	}
	if s.Wait != nil && s.Wait.Reason == "quota" {
		line += fmt.Sprintf("，等额度，下次检查 %d（Unix 秒）", s.Wait.CheckAt)
	}
	if s.Hint != nil {
		line += "，" + *s.Hint
	}
	return line
}

func (d *dispatch) status(app *kit.App, all, fromCard bool) error {
	reg, err := d.git.CheckPoints("dispatch", []kit.Point{kit.Status}, "aigit dispatch install", ready)
	if err != nil {
		return err
	}
	answer := map[string]any{"ok": true, "installed": reg.Complete, "registration": reg, "alarms": []any{}, "held": []any{}}
	if _, nested := os.LookupEnv("AIGIT_IN_PLUGIN_STATUS"); nested && !all && !fromCard {
		app.Say(answer, reg.Text())
		return nil
	}
	sent, err := d.sentCards(all, fromCard)
	if err != nil {
		return err
	}
	lines := []string{reg.Text()}
	var cards, running, held, interrupted []object
	for _, raw := range sent {
		var card object
		if err := kit.Decode(raw, &card); err != nil {
			return err
		}
		if m := card["machine"]; !all && m != nil && m.Kind() != 'n' {
			continue
		}
		cards = append(cards, card)
		var s cardStatus
		if err := kit.Decode(raw, &s); err != nil {
			return err
		}
		if value(s.State) == "closed" || s.Worker != nil && !all {
			continue
		}
		if s.ID == nil {
			return kit.Errorf("protocol", "任务卡状态缺少卡号")
		}
		if s.Worker == nil {
			busy, err := d.running(*s.ID)
			if err != nil {
				return err
			}
			s.Running = &busy
			card["running"] = jsontext.Value(fmt.Sprint(busy))
		}
		lines = append(lines, s.line())
		row := object{"machine": card["worker_machine"]}
		for _, k := range []string{"id", "to", "dir", "log", "state", "reason", "running"} {
			row[k] = card[k]
		}
		switch {
		case kit.Says(s.Running):
			running = append(running, row)
		case value(s.State) == "paused":
			held = append(held, row)
		case value(s.State) != "waiting" && s.Running != nil:
			interrupted = append(interrupted, row)
		}
	}
	answer["cards"], answer["running"], answer["stopped"], answer["interrupted"] = cards, running, held, interrupted
	app.Say(answer, strings.Join(lines, "\n"))
	return nil
}
