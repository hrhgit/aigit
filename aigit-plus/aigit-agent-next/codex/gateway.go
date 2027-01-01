package codex

import (
	"cmp"
	"encoding/json/v2"
	"net/http"
	"net/netip"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type group struct {
	ID                                       string
	Disabled                                 bool
	Rules, Match, Caps, Classifier, RuleOnly any
	Members, Seen, Off, Accounts             []string
}

type provider struct {
	ID                               string
	Disabled                         bool
	Off, Fallback                    any
	OnlyAgents                       []string
	Key                              string
	Keys                             []any
	AgentAccounts                    map[string]string
	AccountModels, AccountModelsSeen map[string][]string
}

type login struct {
	Agent, ID, User, Lapsed string
	On, Paused              bool
}

type route struct {
	Providers     []provider
	Groups        []group
	NoAutoGroups  bool
	AutoGroupSkip []string
	Settings      struct {
		ModelSameAs    any
		CodexNoCredits []string
	}
	Logins []login
	names  []string
	pin    string
}

type reading struct {
	Provider, Kind, Pin, Error, ReadError, From string
	ReadAt                                      any
	Windows                                     []struct {
		Name                   string
		Remaining, Used        *float64
		ResetsAt, NotReadSince any
		Aside, Credits         bool
	}
}

func gateway(cfg config, dir, base, model string) host.Quota {
	read := func(name string, v any) bool {
		raw, err := os.ReadFile(filepath.Join(kit.HomeDir(), ".config", "magpie", name+".json"))
		return err == nil && json.Unmarshal(raw, v, json.MatchCaseInsensitiveNames(true)) == nil
	}
	var local struct{ Addr string }
	remote, err := url.Parse(base)
	if err != nil || remote.Scheme != "http" || !read("gateway", &local) || remote.Host != local.Addr {
		return host.Unknown("none", "route_unknown")
	}
	addr, err := netip.ParseAddrPort(local.Addr)
	if err != nil || !addr.Addr().IsLoopback() {
		return host.Unknown("none", "route_unknown")
	}
	if model == "" {
		return host.Unknown("magpie", "route_unknown")
	}
	var r route
	p := cfg.Providers[cmp.Or(cfg.Provider, "openai")]
	if p.Env != "" || p.Token != "" && p.Token != "magpie" {
		return host.Unknown("magpie", "caller_scope")
	}
	for name, v := range p.Headers {
		switch strings.ToLower(name) {
		case "authorization":
			return host.Unknown("magpie", "caller_scope")
		case "x-magpie-account":
			r.pin = v
		}
	}
	failed := host.Unknown("magpie", "unreadable")
	list, err := catalog(cfg, dir)
	if err != nil || !read("providers", &r) || !read("settings", &r.Settings) {
		return failed
	}
	read("logins", &r.Logins)
	for _, m := range list.Models {
		r.names = append(r.names, m.Model)
	}
	client := http.Client{CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	resp, err := client.Get("http://" + local.Addr + "/v1/magpie/quotas?kept=1&holds=0")
	if err != nil {
		return failed
	}
	defer func() { _ = resp.Body.Close() }()
	var report struct{ Data []reading }
	if resp.StatusCode != 200 || json.UnmarshalRead(resp.Body, &report, json.MatchCaseInsensitiveNames(true)) != nil {
		return failed
	}
	return r.quota(model, report.Data)
}

func (r *route) members(model string) (group, []string) {
	prefix, name, ok := strings.Cut(model, "/")
	if !ok || !slices.Contains(r.names, model) {
		return group{}, nil
	}
	if prefix != "auto" && prefix != "group" {
		return group{}, []string{model}
	}
	id := name
	if prefix == "auto" {
		id = "auto-" + strings.Trim(regexp.MustCompile(`[^a-z0-9]+`).ReplaceAllString(strings.ToLower(name), "-"), "-")
	}
	var g group
	for _, item := range r.Groups {
		if item.ID == id {
			g = item
			break
		}
	}
	if g.Disabled || g.Match != nil || g.Rules != nil || g.Caps != nil || g.Classifier != nil || g.RuleOnly != nil {
		return g, nil
	}
	members := slices.Clone(g.Members)
	if prefix == "auto" && (g.ID == "" || len(g.Seen) > 0) {
		if r.NoAutoGroups || r.Settings.ModelSameAs != nil {
			return g, nil
		}
		for _, entry := range r.names {
			p, m, _ := strings.Cut(entry, "/")
			if m == name && p != "auto" && p != "group" && !slices.Contains(r.AutoGroupSkip, p) && !slices.Contains(g.Seen, entry) {
				members = append(members, entry)
			}
		}
	}
	return g, members
}

func (r *route) quota(model string, rows []reading) host.Quota {
	g, members := r.members(model)
	chosen := map[string]bool{}
	var results []host.Quota
	partial := host.Unknown("magpie", "partial")
	for _, member := range members {
		if slices.Contains(g.Off, member) {
			continue
		}
		path, fixed, _ := strings.Cut(member, "#")
		path, _, _ = strings.Cut(path, ":")
		name, id, _ := strings.Cut(path, "/")
		i := slices.IndexFunc(r.Providers, func(p provider) bool { return p.ID == name })
		if i < 0 {
			results = append(results, partial)
			continue
		}
		p := r.Providers[i]
		off, _ := p.Off.([]any)
		if p.Disabled || p.Off == true || slices.Contains(off, any(id)) || slices.Contains(off, any(path)) || len(p.OnlyAgents) > 0 && !slices.Contains(p.OnlyAgents, "codex") {
			continue
		}
		if !slices.Contains(r.names, path) || p.Fallback != nil {
			results = append(results, partial)
			continue
		}
		if name != "codex" || p.Key != "" || len(p.Keys) > 0 {
			q := partial
			for _, row := range rows {
				if at := host.Timestamp(row.ReadAt); row.Provider == name && row.Kind == "balance" && at != nil {
					q.Reason = "balance_only"
					q.ReadAt = min(q.ReadAt, *at)
				}
			}
			results = append(results, q)
			continue
		}
		assigned := p.AgentAccounts["codex"]
		found := false
		for _, l := range r.Logins {
			if l.Agent != name {
				continue
			}
			found = true
			if !l.On || l.Paused || l.Lapsed != "" {
				continue
			}
			pin := name + "/" + l.ID
			if fixed != "" && fixed != l.ID || assigned != "" && assigned != l.ID && assigned != l.User || r.pin != "" && r.pin != pin || len(g.Accounts) > 0 && !slices.Contains(g.Accounts, pin) {
				continue
			}
			if list, ok := p.AccountModels[l.User]; ok && !slices.Contains(list, id) {
				if seen, ok := p.AccountModelsSeen[l.User]; ok && !slices.Contains(seen, id) {
					results = append(results, partial)
				}
				continue
			}
			if l.ID == "" || l.User == "" {
				results = append(results, partial)
				continue
			}
			if chosen[pin] {
				continue
			}
			chosen[pin] = true
			var matches []reading
			for _, row := range rows {
				if row.Provider == name && row.Kind == "subscription" && row.Pin == pin {
					matches = append(matches, row)
				}
			}
			if len(matches) == 1 {
				results = append(results, matches[0].quota(!slices.Contains(r.Settings.CodexNoCredits, l.User)))
			} else {
				results = append(results, partial)
			}
		}
		if !found {
			results = append(results, partial)
		}
	}
	return combine(results)
}

func (r reading) quota(credits bool) host.Quota {
	q := host.Unknown("magpie", "partial")
	at := host.Timestamp(r.ReadAt)
	if at == nil {
		return q
	}
	q.ReadAt = *at
	if r.Error != "" || r.ReadError != "" || r.From != "" {
		return q
	}
	for _, w := range r.Windows {
		if w.Aside {
			continue
		}
		duration := map[string]int64{"5 hours": 18000, "5h": 18000, "7 days": 604800, "7d": 604800}[w.Name]
		reset := host.Timestamp(w.ResetsAt)
		if duration == 0 || reset == nil || w.NotReadSince != nil {
			return q
		}
		remaining := w.Remaining
		if remaining == nil {
			remaining = host.Remaining(w.Used)
		}
		if remaining != nil && *remaining == 0 && !w.Credits {
			credits = false
		}
		q.Windows = append(q.Windows, host.Window{Duration: duration, Remaining: remaining, ResetAt: reset})
	}
	q.Evaluate(credits)
	return q
}

func combine(results []host.Quota) host.Quota {
	if len(results) == 1 {
		return results[0]
	}
	q := host.Unknown("magpie", "partial")
	q.Complete = len(results) > 0
	allReset := true
	var reset *int64
	for _, v := range results {
		q.ReadAt = min(q.ReadAt, v.ReadAt)
		q.Complete = q.Complete && v.Complete
		q.Windows = append(q.Windows, v.Windows...)
		if v.State == "available" {
			q.State = "available"
		}
		if v.ResetAt == nil {
			allReset = false
		} else if reset == nil || *v.ResetAt < *reset {
			reset = v.ResetAt
		}
	}
	if q.Complete {
		if q.State == "available" {
			q.Reason = "ok"
		} else {
			q.State, q.Reason = "exhausted", "window_limit"
			if allReset {
				q.ResetAt = reset
			}
		}
	}
	return q
}
