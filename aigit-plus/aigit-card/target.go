package main

import (
	"fmt"
	"math"
	"os"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func short(s string) string { return s[:min(8, len(s))] }
func clip(s string, n int) string {
	chars := []rune(s)
	return string(chars[:min(n, len(chars))])
}

func agentEnv(name string) *string {
	if s, ok := os.LookupEnv(name); ok {
		return &s
	}
	return nil
}

func command(dir string, args ...string) (object, error) {
	var out object
	if !slices.Contains(args, "--json") {
		args = append(args, "--json")
	}
	err := kit.Aigit(dir, &out, args...)
	return out, err
}

func machineID(dir string) (string, error) {
	var info struct {
		Machine string `json:"machine"`
	}
	err := kit.Request(dir, object{"op": "main"}, &info)
	return info.Machine, err
}

func machine(dir, name string) (*string, error) {
	me, err := machineID(dir)
	if err != nil {
		return nil, err
	}
	if name == me {
		return nil, nil
	}
	var status struct {
		Machines []struct {
			ID        *string  `json:"machine"`
			Name      *string  `json:"name"`
			Self      *bool    `json:"self"`
			Forgotten *bool    `json:"forgotten"`
			Facts     []string `json:"facts" kit:"optional"`
		} `json:"machines"`
	}
	if err := kit.Aigit(dir, &status, "multi", "machines", "--json"); err != nil {
		return nil, kit.Errorf("no_multi", "指定机器要先启用多机同步，见 aigit multi")
	}
	var machines []kit.Machine
	for _, m := range status.Machines {
		machines = append(machines, kit.Machine{ID: m.ID, Name: m.Name, Self: m.Self, Forgotten: m.Forgotten})
	}
	m, err := kit.FindMachine(machines, name)
	if err != nil {
		return nil, kit.Errorf("machine", "%v", err)
	}
	if *m.ID == me {
		return nil, nil
	}
	for _, row := range status.Machines {
		if equal(row.ID, m.ID) && slices.Contains(row.Facts, "card") {
			return m.ID, nil
		}
	}
	return nil, kit.Errorf("no_card", "机器 %s 还没装任务卡，收不到这张卡", name)
}

type model struct {
	Model   string    `json:"model"`
	Efforts *[]string `json:"efforts"`
}

type host struct {
	Agent  string  `json:"agent"`
	OK     bool    `json:"ok"`
	Models []model `json:"models" kit:"optional"`
}

type candidate struct {
	ID        string  `json:"machine"`
	Dispatch  *bool   `json:"dispatch"`
	Busy      *uint64 `json:"busy"`
	Self      *bool   `json:"self"`
	Stale     *bool   `json:"stale"`
	Forgotten *bool   `json:"forgotten"`
	Missing   *bool   `json:"missing_on_remote"`
	Hosts     []host  `json:"hosts" kit:"optional"`
}

func choose(all []candidate, to, name, effort string) (string, error) {
	var best *candidate
	load := func(m *candidate) uint64 {
		if m.Busy == nil {
			return math.MaxUint64
		}
		return *m.Busy
	}
	for i := range all {
		m := &all[i]
		if !kit.Says(m.Dispatch) || kit.Says(m.Stale) || kit.Says(m.Forgotten) || kit.Says(m.Missing) {
			continue
		}
		matches := slices.ContainsFunc(m.Hosts, func(h host) bool {
			return h.Agent == to && h.OK && slices.ContainsFunc(h.Models, func(v model) bool {
				return v.Model == name && v.Efforts != nil && (len(*v.Efforts) == 0 || slices.Contains(*v.Efforts, effort))
			})
		})
		if !matches {
			continue
		}
		if best == nil || load(m) < load(best) || load(m) == load(best) &&
			(kit.Says(m.Self) &&
				!kit.Says(best.Self) || kit.Says(m.Self) == kit.Says(best.Self) &&
				m.ID < best.ID) {
			best = m
		}
	}
	if best == nil {
		return "", kit.Errorf("no_candidate", "没有确认可派给 %s 的机器（%s / %s）", to, name, effort)
	}
	return best.ID, nil
}

func (p *plan) vet(dir string) (string, error) {
	if p.To == nil || p.Model == nil || p.Effort == nil {
		return "", nil
	}
	to, name, effort := *p.To, *p.Model, *p.Effort
	if value(p.On) == "auto" {
		var list struct {
			Machines []candidate `json:"machines"`
		}
		if err := kit.Aigit(dir, &list, "dispatch", "models", "--all-machines", "--json"); err != nil {
			return "", err
		}
		id, err := choose(list.Machines, to, name, effort)
		if err != nil {
			return "", err
		}
		p.On = &id
	}
	args := []string{"agent", "models", to, "--json"}
	remote := false
	if p.On != nil {
		id, err := machine(dir, *p.On)
		if err != nil {
			return "", err
		}
		if id != nil {
			p.On = id
			args[0] = "dispatch"
			args = append(args, "--on", *id)
			remote = true
		}
	}
	var list struct {
		OK       *bool   `json:"ok"`
		Message  *string `json:"message"`
		Error    *string `json:"error"`
		Complete *bool   `json:"complete"`
		Dispatch *bool   `json:"dispatch"`
		Models   []model `json:"models" kit:"optional"`
	}
	data, _, err := kit.AigitOutput(dir, args...)
	if err == nil {
		err = kit.Decode(data, &list)
	}
	if remote && equal(list.Dispatch, ptr(false)) {
		return "", kit.Errorf("no_dispatcher", "目标机器没有启用派工，请先运行 aigit dispatch install")
	}
	if err != nil || !kit.Says(list.OK) {
		why := *first(list.Message, ptr("aigit-agent 没有回答"))
		if value(list.Error) == "host_unavailable" {
			return "", kit.Errorf("host", "不能派给 %s：%s", to, why)
		}
		return "没能核对模型和思考强度：" + why, nil
	}
	var names []string
	for _, m := range list.Models {
		names = append(names, m.Model)
		if m.Model != name {
			continue
		}
		efforts := value(m.Efforts)
		if len(efforts) > 0 && !slices.Contains(efforts, effort) {
			return "", kit.Errorf("effort", "%s 没有思考强度 %s，可用：%s", name, effort, strings.Join(efforts, "、"))
		}
		if remote && list.Dispatch == nil {
			return "目标机器还没上报是否已启用派工", nil
		}
		return "", nil
	}
	if !kit.Says(list.Complete) {
		return fmt.Sprintf("%s 没有列出模型 %s，写错的话开工时才会报错", to, name), nil
	}
	return "", kit.Errorf("model", "%s 没有模型 %s，现有：%s", to, name, strings.Join(names, "、"))
}

func (r repository) listeners() ([]string, error) {
	entries, err := r.git.ConfigRegexp(`^aigit-card\.ready\.`, false)
	var names []string
	for _, e := range entries {
		if e.Value == "v1" {
			names = append(names, e.Key[strings.LastIndex(e.Key, ".")+1:])
		}
	}
	return names, err
}

func (r repository) check(p *plan) error {
	if p.To == nil {
		if p.assigns() {
			return kit.Errorf("usage", "--model、--effort、--speed、--on 要和 --to 一起用")
		}
		return nil
	}
	if p.Model == nil || p.Effort == nil {
		return kit.Errorf("usage", "派出去的卡要写明 --model 和 --effort")
	}
	if p.On != nil {
		id, err := machine(r.work, *p.On)
		if err != nil {
			return err
		}
		p.On = id
	}
	if p.On == nil {
		listeners, err := r.listeners()
		if err != nil {
			return err
		}
		if len(listeners) == 0 {
			return kit.Errorf("no_dispatcher", "本机没有登记派工插件，先运行 aigit dispatch install")
		}
	}
	return nil
}

func (s settings) requested() bool { return s.Model != nil || s.Effort != nil || s.Speed != nil }
func (s settings) apply(p *plan)   { p.update(plan{Model: s.Model, Effort: s.Effort, Speed: s.Speed}) }
func (d destination) apply(p *plan) {
	p.To = first(d.To, p.To)
	d.settings.apply(p)
}

func (c *card) hasSession() bool {
	host, id, ok := strings.Cut(value(c.Agent), "/")
	return c.Dir != "" && ok && equal(c.To, &host) && strings.TrimSpace(id) != ""
}

func (s settings) prepare(c *card) (string, error) {
	if !c.here() {
		return "", kit.Errorf("not_dispatched", "只有派工卡可以调整续做配置")
	}
	if !c.canResume() || c.Moving != nil {
		return "", kit.Errorf("not_stopped", "请先停下任务，等交接结束后再续做")
	}
	if !c.hasSession() {
		return "", kit.Errorf("no_session", "找不到原会话，无法按新配置续做")
	}
	if s.Speed != nil &&
		*s.Speed != "standard" &&
		*s.Speed != "fast" || s.Model != nil &&
		strings.TrimSpace(*s.Model) == "" || s.Effort != nil &&
		strings.TrimSpace(*s.Effort) == "" {
		return "", kit.Errorf("usage", "模型和强度不能为空，速度须为 standard 或 fast")
	}
	p := c.plan
	s.apply(&p)
	return p.vet(c.Dir)
}
