package codex

import (
	"bufio"
	"cmp"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"os/exec"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type rpc func(string, any, any) error

func withServer(dir string, query func(rpc) error) error {
	cmd := exec.Command("codex", "app-server")
	cmd.Dir = dir
	input, err := cmd.StdinPipe()
	if err != nil {
		return err
	}
	output, err := cmd.StdoutPipe()
	if err != nil {
		return err
	}
	if err = cmd.Start(); err != nil {
		return err
	}
	defer func() { _ = input.Close(); _ = cmd.Process.Kill(); _ = cmd.Wait() }()
	lines := bufio.NewReader(output)
	id := 0
	call := func(method string, params, dest any) error {
		id++
		data, err := json.Marshal(map[string]any{"id": id, "method": method, "params": params})
		if err != nil {
			return err
		}
		if _, err = input.Write(append(data, '\n')); err != nil {
			return err
		}
		for {
			line, err := lines.ReadBytes('\n')
			if err != nil {
				return err
			}
			var reply struct {
				ID     int            `json:"id"`
				Result jsontext.Value `json:"result"`
			}
			if json.Unmarshal(line, &reply) != nil || reply.ID != id {
				continue
			}
			if len(reply.Result) == 0 {
				return fmt.Errorf("Codex 拒绝了 %s", method)
			}
			return json.Unmarshal(reply.Result, dest, json.MatchCaseInsensitiveNames(true))
		}
	}
	var hello any
	if err = call("initialize", map[string]any{"clientInfo": map[string]string{"name": "aigit", "version": "1"}}, &hello); err != nil {
		return err
	}
	if _, err = fmt.Fprintln(input, `{"method":"initialized"}`); err != nil {
		return err
	}
	return query(call)
}

type span struct {
	Minutes int64    `json:"windowDurationMins"`
	Used    *float64 `json:"usedPercent"`
	Reset   *int64   `json:"resetsAt"`
}

type bucket struct {
	ID        string `json:"limitId"`
	Primary   *span  `json:"primary"`
	Secondary *span  `json:"secondary"`
	Blocked   bool   `json:"spendControlReached"`
	Credits   struct {
		Unlimited bool `json:"unlimited"`
		Has       bool `json:"hasCredits"`
	} `json:"credits"`
}

func (Host) Quota(dir, model string) (host.Quota, error) {
	cfg, err := settings(dir)
	if err != nil {
		return host.Unknown("none", "config"), nil
	}
	model = cmp.Or(model, cfg.Model)
	name := cmp.Or(cfg.Provider, "openai")
	p, custom := cfg.Providers[name]
	base := cmp.Or(cfg.URL, os.Getenv("OPENAI_BASE_URL"))
	if custom {
		base = p.URL
	}
	if custom || name != "openai" || base != "" && strings.TrimRight(base, "/") != "https://api.openai.com/v1" {
		return gateway(cfg, dir, base, model), nil
	}
	q := host.Unknown("direct", "partial")
	err = withServer(dir, func(call rpc) error {
		var user struct {
			Account struct {
				Type string `json:"type"`
				ID   string `json:"accountId"`
			} `json:"account"`
		}
		if err := call("account/read", map[string]bool{"refreshToken": false}, &user); err != nil || user.Account.Type != "chatgpt" {
			return kit.Errorf("account", "没有订阅读数")
		}
		var limits struct {
			ID      string             `json:"accountId"`
			One     *bucket            `json:"rateLimits"`
			All     map[string]*bucket `json:"rateLimitsByLimitId"`
			Allowed *bool              `json:"ordinaryUsageAllowed"`
		}
		if err := call("account/rateLimits/read", map[string]bool{"excludeResetCreditDetails": true}, &limits); err != nil {
			return err
		}
		if limits.ID != "" && user.Account.ID != "" && limits.ID != user.Account.ID {
			return nil
		}
		b := limits.One
		if len(limits.All) > 0 {
			b = limits.All[model]
			if b == nil {
				for _, v := range limits.All {
					if v != nil && v.ID == model && model != "" {
						b = v
						break
					}
				}
			}
			if b == nil && !strings.HasSuffix(model, "-spark") {
				b = limits.All["codex"]
			}
		} else if b != nil && b.ID != model && (b.ID != "codex" && b.ID != "" || strings.HasSuffix(model, "-spark")) {
			return nil
		}
		if b == nil {
			return nil
		}
		if b.Blocked {
			q.Reason = "billing"
			return nil
		}
		for _, w := range []*span{b.Primary, b.Secondary} {
			if w != nil {
				q.Windows = append(q.Windows, host.Window{Duration: w.Minutes * 60, Remaining: host.Remaining(w.Used), ResetAt: w.Reset})
			}
		}
		q.Evaluate(b.Credits.Has || b.Credits.Unlimited)
		if limits.Allowed != nil {
			if !*limits.Allowed && q.State == "available" {
				q = host.Unknown("direct", "partial")
			} else if *limits.Allowed && b.ID == "codex" {
				q.State, q.Reason, q.ResetAt = "available", "ok", nil
			}
		}
		return nil
	})
	if err != nil {
		q.Reason = "unreadable"
	}
	return q, nil
}
