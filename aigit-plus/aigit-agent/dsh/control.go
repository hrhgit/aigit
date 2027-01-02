package dsh

import (
	"encoding/json/v2"
	"os"
	"os/exec"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"go.yaml.in/yaml/v3"
)

func (Host) Identify() string { return os.Getenv("DSH_SESSION_ID") }

func (Host) Plan(a host.Launch) (*exec.Cmd, func(), error) {
	if strings.TrimSpace(a.Prompt) == "" {
		return nil, nil, kit.Errorf("usage", "dsh 单轮启动需要 --prompt")
	}
	args := []string{"--profile", "headless"}
	var cleanup func()
	if a.Model != "" || a.Effort != "" {
		provider, id, _ := strings.Cut(a.Model, "/")
		if provider == "" || id == "" {
			return nil, nil, kit.Errorf("usage", "dsh 需要 --model 提供方/模型")
		}
		config := map[string]string{"provider": provider, "model": id}
		if a.Effort != "" {
			config["reasoningEffort"] = a.Effort
		}
		patch, err := json.Marshal([]any{map[string]any{"id": "agent-default-model", "config": config}})
		if err != nil {
			return nil, nil, err
		}
		f, err := os.CreateTemp("", "model-*.json")
		if err != nil {
			return nil, nil, err
		}
		cleanup = func() { _ = os.Remove(f.Name()) }
		_, err = f.Write(patch)
		if closeErr := f.Close(); err == nil {
			err = closeErr
		}
		if err != nil {
			cleanup()
			return nil, nil, err
		}
		args = append(args, "--patch", f.Name())
	}
	args = append(args, "--json")
	if a.Session != "" {
		args = append(args, "--session-id", a.Session)
	}
	if a.Unattended {
		args = append(args, "--permission-mode", "danger-full-access", "--approval-policy", "never")
	}
	cmd := host.Native(a, append(args, "-")...)
	cmd.Stdin = strings.NewReader(a.Prompt)
	return cmd, cleanup, nil
}

func (Host) SessionID(line []byte) string {
	var row struct {
		ID string `json:"sessionId"`
	}
	if json.Unmarshal(line, &row) != nil {
		return ""
	}
	return row.ID
}

func (Host) Recent(t host.Target, n int) ([]host.Item, error) {
	path, err := history(t)
	if err != nil {
		return nil, err
	}
	if strings.HasSuffix(path, ".zstd") {
		return packedTail(path, n)
	}
	return host.Tail(path, n, historyItems)
}

func (Host) Outputs(t host.Target, q host.OutputQuery) (host.OutputPage, error) {
	path, err := history(t)
	if err != nil {
		return host.OutputPage{}, kit.Errorf("no_history", "%v", err)
	}
	if strings.HasSuffix(path, ".zstd") {
		return packedOutputs(path, q)
	}
	return host.ReadOutputs(path, q, historyItems, recorded)
}

func historyItems(raw []byte) host.HistoryRow {
	var row struct {
		Type string `json:"type"`
		Time int64  `json:"time"`
		Data struct {
			Content any `json:"content"`
			Source  struct {
				Kind string `json:"kind"`
			} `json:"source"`
			Message struct {
				Content any `json:"content"`
			} `json:"message"`
		} `json:"data"`
	}
	if json.Unmarshal(raw, &row) != nil || (row.Data.Source.Kind == bridge || row.Data.Source.Kind == "aigit" || row.Data.Source.Kind == "runtime-context") {
		return host.HistoryRow{}
	}
	h := host.HistoryRow{}
	if row.Time != 0 {
		h.At = time.UnixMilli(row.Time)
	}
	switch row.Type {
	case "user/message":
		h.Items = host.Content(row.Time/1000, "user", row.Data.Content)
	case "assistant/message":
		h.Items = host.Content(row.Time/1000, "agent", row.Data.Message.Content)
	}
	return h
}

func (Host) Models(dir string) (host.Catalog, error) {
	var c host.Catalog
	out, err := host.Output(dir, "dsh", "", "--profile", "headless", "--dump-config")
	if err != nil {
		return c, err
	}
	var root yaml.Node
	if err := yaml.Unmarshal(out, &root); err != nil {
		return c, err
	}
	providers(&root, &c)
	return c, nil
}

func field(node *yaml.Node, key string) *yaml.Node {
	if node.Kind == yaml.MappingNode {
		for i := 0; i < len(node.Content); i += 2 {
			if node.Content[i].Value == key {
				return node.Content[i+1]
			}
		}
	}
	return &yaml.Node{}
}

func providers(node *yaml.Node, c *host.Catalog) {
	entries := field(node, "providers")
	if entries.Kind == yaml.MappingNode {
		for i := 0; i < len(entries.Content); i += 2 {
			for _, m := range field(entries.Content[i+1], "models").Content {
				var efforts []string
				levels := field(m, "reasoningEfforts")
				for j := 0; j < len(levels.Content); j += 2 {
					efforts = append(efforts, levels.Content[j].Value)
				}
				if id := field(m, "id").Value; id != "" {
					c.Add(entries.Content[i].Value+"/"+id, efforts)
				}
			}
		}
	}
	for _, child := range node.Content {
		providers(child, c)
	}
}
