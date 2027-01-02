package codex

import (
	"cmp"
	"encoding/json/v2"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"github.com/pelletier/go-toml/v2"
)

func (Host) SupportsSpeed() {}

func (Host) Identify() string { return os.Getenv("CODEX_THREAD_ID") }

func (Host) Plan(a host.Launch) (*exec.Cmd, func(), error) {
	var args []string
	if a.Prompt != "" {
		args = append(args, "exec")
	}
	if a.Session != "" {
		args = append(args, "resume")
	}
	if a.Prompt != "" {
		args = append(args, "--json", "--skip-git-repo-check")
	}
	if a.Unattended {
		args = append(args, "--dangerously-bypass-approvals-and-sandbox")
	}
	if a.Model != "" {
		args = append(args, "--model="+a.Model)
	}
	if a.Effort != "" {
		args = append(args, "-c", "model_reasoning_effort="+strconv.Quote(a.Effort))
	}
	if a.Speed != "" {
		args = append(args, "--service-tier", a.Speed)
	}
	args = append(args, "--")
	if a.Session != "" {
		args = append(args, a.Session)
	}
	if a.Prompt == "" {
		return host.Native(a, args...), nil, nil
	}
	cmd := host.Native(a, append(args, "-")...)
	cmd.Stdin = strings.NewReader(a.Prompt)
	return cmd, nil, nil
}

func (Host) SessionID(line []byte) string {
	var row struct {
		ID string `json:"thread_id"`
	}
	if json.Unmarshal(line, &row) != nil {
		return ""
	}
	return row.ID
}

func transcript(t host.Target) string {
	if path := t.Address["transcript"]; path != "" {
		return path
	}
	home := host.Home("CODEX_HOME", ".codex")
	for _, pattern := range []string{"sessions/*/*/*", "archived_sessions"} {
		paths, _ := filepath.Glob(filepath.Join(home, pattern, "rollout-*-"+t.Session+".jsonl"))
		if len(paths) == 1 {
			return paths[0]
		}
	}
	return ""
}

func (Host) Recent(t host.Target, n int) ([]host.Item, error) {
	return host.Tail(transcript(t), n, recentRow)
}

func (Host) Outputs(t host.Target, q host.OutputQuery) (host.OutputPage, error) {
	return host.ReadOutputs(transcript(t), q, recentRow, recorded)
}

func recentRow(raw []byte) host.HistoryRow {
	var row struct {
		Type    string `json:"type"`
		At      string `json:"timestamp"`
		Payload struct {
			Type    string `json:"type"`
			Role    string `json:"role"`
			Content any    `json:"content"`
			Name    string `json:"name"`
			Args    any    `json:"arguments"`
			Input   any    `json:"input"`
		} `json:"payload"`
	}
	if json.Unmarshal(raw, &row) != nil || row.Type != "response_item" {
		return host.HistoryRow{}
	}
	p := row.Payload
	h := host.HistoryRow{At: host.Clock(row.At)}
	switch p.Type {
	case "message":
		if p.Role == "user" || p.Role == "assistant" {
			h.Items = host.Content(h.Seconds(), map[string]string{"user": "user", "assistant": "agent"}[p.Role], p.Content)
		}
	case "function_call", "custom_tool_call":
		h.Items = []host.Item{{At: h.Seconds(), Who: "tool", Tool: p.Name, Args: cmp.Or(p.Args, p.Input)}}
	}
	return h
}

type config struct {
	Catalog   string            `toml:"model_catalog_json"`
	Model     string            `toml:"model"`
	Provider  string            `toml:"model_provider"`
	URL       string            `toml:"openai_base_url"`
	Profile   string            `toml:"profile"`
	Profiles  map[string]config `toml:"profiles"`
	Providers map[string]struct {
		URL     string            `toml:"base_url"`
		Headers map[string]string `toml:"http_headers"`
		Env     string            `toml:"env_key"`
		Token   string            `toml:"experimental_bearer_token"`
	} `toml:"model_providers"`
}

func settings(dir string) (config, error) {
	var cfg config
	var layers []string
	home := host.Home("CODEX_HOME", ".codex")
	for at := dir; at != ""; at = filepath.Dir(at) {
		if d := filepath.Join(at, ".codex"); d != home {
			layers = append(layers, d)
		}
		if _, err := os.Stat(filepath.Join(at, ".git")); err == nil || filepath.Dir(at) == at {
			break
		}
	}
	layers = append(layers, home)
	for i := len(layers) - 1; i >= 0; i-- {
		data, err := os.ReadFile(filepath.Join(layers[i], "config.toml"))
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			return cfg, err
		}
		if err = toml.Unmarshal(data, &cfg); err != nil {
			return cfg, err
		}
	}
	if cfg.Profile != "" {
		p, ok := cfg.Profiles[cfg.Profile]
		if !ok {
			return cfg, kit.Errorf("config", "找不到 Codex 配置 %s", cfg.Profile)
		}
		cfg.Model = cmp.Or(p.Model, cfg.Model)
		cfg.Provider = cmp.Or(p.Provider, cfg.Provider)
		cfg.URL = cmp.Or(p.URL, cfg.URL)
		cfg.Catalog = cmp.Or(p.Catalog, cfg.Catalog)
	}
	return cfg, nil
}

func (Host) Models(dir string) (host.Catalog, error) {
	cfg, err := settings(dir)
	if err != nil {
		return host.Catalog{}, err
	}
	return catalog(cfg, dir)
}

func catalog(cfg config, dir string) (host.Catalog, error) {
	files := []string{"magpie-desktop-models.json", "magpie-models.json", "models_cache.json"}
	if cfg.Catalog != "" {
		files = []string{cfg.Catalog}
	}
	for _, path := range files {
		if !filepath.IsAbs(path) {
			path = filepath.Join(host.Home("CODEX_HOME", ".codex"), path)
		}
		raw, err := os.ReadFile(path)
		if err != nil {
			continue
		}
		if c := parseModels(raw); len(c.Models) > 0 {
			return c, nil
		}
	}
	// 有些 CLI 只经 app-server 给出当前账号的模型。
	var c host.Catalog
	err := withServer(dir, func(call rpc) error {
		var page struct {
			Data []modelRow `json:"data"`
			Next string     `json:"nextCursor"`
		}
		for {
			params := map[string]any{}
			if page.Next != "" {
				params["cursor"] = page.Next
			}
			page.Next = ""
			if err := call("model/list", params, &page); err != nil {
				return err
			}
			addModels(&c, page.Data)
			if page.Next == "" {
				c.Complete = true
				return nil
			}
		}
	})
	return c, err
}

type modelRow struct {
	Slug    string `json:"slug"`
	Model   string `json:"model"`
	ID      string `json:"id"`
	Levels  []any  `json:"supported_reasoning_levels"`
	Efforts []any  `json:"supported_reasoning_efforts"`
}

func parseModels(raw []byte) host.Catalog {
	var items []modelRow
	var doc struct {
		Models []modelRow `json:"models"`
		Data   []modelRow `json:"data"`
	}
	opts := json.MatchCaseInsensitiveNames(true)
	if json.Unmarshal(raw, &doc, opts) == nil {
		items = append(doc.Models, doc.Data...)
	} else if json.Unmarshal(raw, &items, opts) != nil {
		return host.Catalog{}
	}
	c := host.Catalog{Complete: true}
	addModels(&c, items)
	return c
}

func addModels(c *host.Catalog, items []modelRow) {
	for _, m := range items {
		var efforts []string
		for _, v := range append(m.Levels, m.Efforts...) {
			effort, _ := v.(string)
			if obj, ok := v.(map[string]any); ok {
				for _, key := range []string{"effort", "reasoningEffort", "reasoning_effort"} {
					if text, ok := obj[key].(string); ok {
						effort = text
						break
					}
				}
			}
			if effort != "" {
				efforts = append(efforts, effort)
			}
		}
		c.Add(cmp.Or(m.Slug, m.Model, m.ID), efforts)
	}
}
