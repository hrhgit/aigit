package main

import (
	"encoding/json/v2"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"io"
	"os"
)

func sendBatch(dir, _ string, calls []noticeCall, clear bool) []string {
	failures := make([]string, len(calls))
	for i, c := range calls {
		it := c.it
		args := kit.RecallArgs("fix", it.Key)
		if !clear {
			targets, err := kit.Writers(dir, it.Paths, true)
			if err != nil {
				failures[i] = kit.AsError(err).Code
				continue
			}
			args = append(kit.SayArgs("fix", it.Key, targets[0], it.Text, it.Paths, it.Need == "act"), "--check")
		}
		if err := invoke(dir, nil, &struct{}{}, args...); err != nil {
			failures[i] = "tell_failed"
			if kit.IsCode(err, "plugin_not_found") {
				failures[i] = "no_agent"
			}
		}
	}
	return failures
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
