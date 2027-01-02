package main

import (
	"bytes"
	"encoding/json/v2"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"io"
	"os"
)

func noticeError(err error) string {
	switch kit.AsError(err).Code {
	case "plugin_not_found":
		return "no_agent"
	case "no_session":
		return "no_session"
	}
	return "tell_failed"
}

// 查询收件人和送话都可能回调发送者。把已持有的目录锁沿调用链传下去。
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
	var data []byte
	run := func(dir string, into any, args ...string) error {
		cmd := kit.Command(dir, "", args...)
		cmd.Env = append(cmd.Env, "AIGIT_LOCKS="+string(env))
		cmd.Stdin = bytes.NewReader(data)
		raw, runErr := cmd.Output()
		if err := kit.Checked(raw, into, "agent "+args[1]); err != nil {
			return err
		}
		return runErr
	}
	op := "recall"
	var writers *kit.WriterList
	if !clear {
		op = "say"
		writers, err = kit.ReadWriters(dir, run)
		if err != nil {
			for i := range failed {
				failed[i] = noticeError(err)
			}
			return failed
		}
	}
	var items []reply
	var indices []int
	for i, c := range calls {
		it := c.it
		params := reply{"key": it.Key, "from": "fix"}
		if !clear {
			name, actor, err := writers.Responsible(it.Paths)
			if err != nil {
				failed[i] = noticeError(err)
				continue
			}
			need := "read"
			if it.Need == "act" {
				need = "act"
			}
			params["to"], params["text"], params["check"] = name, it.Text, true
			params["need"], params["when"] = need, kit.WriterWhen(it.Paths, need == "act", actor)
			if actor != "" {
				params["actor"] = actor
			}
		}
		indices = append(indices, i)
		items = append(items, params)
	}
	if len(items) == 0 {
		return failed
	}
	data, err = json.Marshal(reply{"items": items})
	if err != nil {
		return failed
	}
	var answer struct {
		Protocol int `json:"protocol"`
		Results  []struct {
			OK    bool   `json:"ok"`
			Key   string `json:"key" kit:"optional"`
			Error string `json:"error" kit:"optional"`
		} `json:"results"`
	}
	if err := run(dir, &answer, "agent", op, "--input", "--json"); err != nil {
		for _, i := range indices {
			failed[i] = noticeError(err)
		}
	} else if answer.Protocol == 1 && len(answer.Results) == len(indices) {
		for n, v := range answer.Results {
			i := indices[n]
			if v.Key != calls[i].it.Key {
				continue
			}
			if v.OK {
				failed[i] = ""
			} else if v.Error == "no_session" {
				failed[i] = "no_session"
			}
		}
	}
	return failed
}

// 送之前读已发布的快照。发送方可能还持有写锁，不能再等它。
func (s *service) checkMessage() error {
	var e struct {
		Type string `json:"type"`
		Dir  string `json:"dir"`
		Data struct {
			Key string `json:"key"`
		} `json:"data"`
	}
	raw, err := io.ReadAll(os.Stdin)
	if err != nil {
		return err
	}
	if err = kit.Decode(raw, &e); err != nil {
		return err
	}
	if e.Type != "message.check" {
		return kit.Errorf("protocol", "需要 message.check")
	}
	if err = s.load(); err != nil {
		return err
	}
	result := reply{"drop": "resolved"}
	for id, j := range s.state.Jobs {
		if j.Resolved || j.Abandoned || j.Checking {
			continue
		}
		if j.Handoff != nil && e.Data.Key == "fix:"+id && !j.Handoff.Verifying {
			result = reply{"keep": true}
			break
		}
		for _, it := range j.Items {
			if it.Key != e.Data.Key || it.Checking {
				continue
			}
			if it.Anchor != "" {
				s.main = it.Anchor
				if !s.current() {
					continue
				}
			}
			if it.Version != "" {
				var status struct {
					Status *struct {
						Version *struct {
							Commit string `json:"commit"`
						} `json:"version" kit:"nullable"`
					} `json:"status" kit:"nullable"`
				}
				if err := kit.Aigit(e.Dir, &status, "status", "--no-plugins", "--json"); err != nil {
					return err
				}
				if status.Status == nil || status.Status.Version == nil || status.Status.Version.Commit != it.Version {
					continue
				}
			}
			result = reply{"keep": true}
		}
	}
	out, err := json.Marshal(result)
	if err != nil {
		return err
	}
	kit.Line(string(out))
	return nil
}
