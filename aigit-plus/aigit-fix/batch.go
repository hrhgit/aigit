package main

import (
	"bytes"
	"encoding/json/v2"
	"os"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func noticeArgs(it item, clear, batch bool) []string {
	args := []string{"--key", it.Key}
	if clear {
		return append(args, "--clear")
	}
	args = append(args, "--to-responsible")
	if it.Need == "act" {
		args = append(args, "--todo")
	}
	if batch {
		for _, p := range it.Paths {
			args = append(args, "--path", p)
		}
	} else if len(it.Paths) > 0 {
		args = append(args, "--paths-from", "-")
	}
	args = append(args, "--text", it.Text)
	if it.Version != "" {
		args = append(args, "--version", it.Version)
	}
	return args
}

func sendBatch(dir, path string, calls []noticeCall, clear bool) []string {
	failed := make([]string, len(calls))
	for i := range failed {
		failed[i] = "tell_failed"
	}
	var locks []reply
	if raw := os.Getenv("AIGIT_LOCKS"); raw != "" {
		if err := kit.Decode([]byte(raw), &locks); err != nil {
			return failed
		}
	}
	env, err := json.Marshal(append(locks, reply{"path": path, "pid": os.Getpid()}))
	if err != nil {
		return failed
	}
	args := []string{"agent", "tell"}
	var data []byte
	if len(calls) == 1 {
		it := calls[0].it
		args = append(args, noticeArgs(it, clear, false)...)
		if !clear && len(it.Paths) > 0 {
			data = []byte(strings.Join(it.Paths, "\n") + "\n")
		}
	} else {
		args = append(args, "--batch")
		var items [][]string
		for _, c := range calls {
			items = append(items, noticeArgs(c.it, clear, true))
		}
		data, err = json.Marshal(reply{"protocol": 1, "items": items})
		if err != nil {
			return failed
		}
	}
	cmd := kit.Command(dir, "", append(args, "--json")...)
	cmd.Env = append(cmd.Env, "AIGIT_LOCKS="+string(env))
	cmd.Stdin = bytes.NewReader(data)
	raw, runErr := cmd.Output()
	var answer struct {
		Protocol int `json:"protocol" kit:"optional"`
		Results  []struct {
			OK  bool   `json:"ok"`
			Key string `json:"key" kit:"optional"`
		} `json:"results" kit:"optional"`
	}
	if err = kit.Checked(raw, &answer, "agent tell"); err != nil {
		if kit.AsError(err).Code == "plugin_not_found" {
			for i := range failed {
				failed[i] = "no_agent"
			}
		}
		return failed
	}
	if runErr != nil {
		return failed
	}
	if len(calls) == 1 {
		failed[0] = ""
	} else if answer.Protocol == 1 && len(answer.Results) == len(calls) {
		for i, v := range answer.Results {
			if v.OK && v.Key == calls[i].it.Key {
				failed[i] = ""
			}
		}
	}
	return failed
}
