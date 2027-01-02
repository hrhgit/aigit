// Package command 供普通规则和流程共用同一套 run 参数和输出。
package command

import (
	"bytes"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	maxOutput = 1 << 20
	runWait   = time.Minute
)

func Run(dir, given string) (jsontext.Value, error) {
	var c struct {
		Command []string `json:"command"`
		Dir     string   `json:"dir"`
		Input   string   `json:"input"`
		Timeout string   `json:"timeout"`
	}
	if err := json.Unmarshal([]byte(given), &c, json.RejectUnknownMembers(true)); err != nil {
		return nil, kit.Errorf("usage", "run 的选项写错了，能写 dir、input、timeout")
	}
	limit := runWait
	if c.Timeout != "" {
		var err error
		if limit, err = time.ParseDuration(c.Timeout); err != nil {
			return nil, kit.Errorf("usage", "timeout 写多长时间，例如 30s")
		}
	}
	if len(c.Command) == 0 {
		return nil, kit.Errorf("usage", "run 要写命令")
	}
	if c.Dir != "" {
		dir = c.Dir
	}
	cmd := kit.Command(dir, c.Command[0], c.Command[1:]...)
	var out, errs bytes.Buffer
	cmd.Stdin, cmd.Stdout, cmd.Stderr = strings.NewReader(c.Input), &out, &errs
	cmd.WaitDelay = 200 * time.Millisecond
	group, err := kit.StartGroup(cmd)
	if err != nil {
		return nil, err
	}
	defer group.Close()
	ctx, cancel := context.WithTimeout(context.Background(), limit)
	defer cancel()
	select {
	case <-group.Done():
	case <-ctx.Done():
		_ = group.Finish(0)
		return nil, kit.Errorf("timeout", "%s 超过 %s 没做完", c.Command[0], limit)
	}
	state, _ := group.Wait()
	code := kit.ExitCode(state)
	data, err := json.Marshal(map[string]any{
		"ok": code == 0, "code": code, "out": tail(out.Bytes()), "err": tail(errs.Bytes()),
	})
	if err != nil {
		return nil, err
	}
	return data, nil
}

// tail 太长时留末尾，报错多半在那里。
func tail(out []byte) string {
	return strings.ToValidUTF8(string(out[max(0, len(out)-maxOutput):]), "�")
}
