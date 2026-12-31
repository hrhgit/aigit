package main

import (
	"bytes"
	"cmp"
	"context"
	"fmt"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
)

// 插件的扩展字段要原样转交。只有用于索引、比较的字段才取成具体类型。
type object = webkit.Object

var (
	decodeObject = webkit.DecodeObject
	encode       = webkit.Encode
	obj          = webkit.Obj
	str          = webkit.Str
	integer      = webkit.Integer
	number       = webkit.Number
	decimal      = webkit.Decimal
	parseInt     = webkit.ParseInt
	rows         = webkit.Rows
	stringsOf    = webkit.StringsOf
	selectFields = webkit.SelectFields
	clip         = webkit.Clip
	byTime       = webkit.ByTime
)

func sortedKeys[T any](m map[string]T) []string { return webkit.SortedKeys(m) }

type source struct {
	ctx context.Context
	dir string
	git *kit.Git
	cfg config
}

type result struct {
	value object
	err   error
}

type reply struct {
	value  object
	ok     bool
	stderr string
}

func (r reply) message() string {
	if msg := str(r.value["message"]); strings.TrimSpace(msg) != "" {
		return msg
	}
	if r.stderr != "" {
		return r.stderr
	}
	if r.value == nil {
		return "输出不是 JSON"
	}
	return ""
}

func (r reply) checked(args []string) result {
	if r.ok {
		return result{value: r.value}
	}
	return result{err: fmt.Errorf("aigit %s：%s", strings.Join(args, " "), cmp.Or(r.message(), "退出码不是 0，没说原因"))}
}

// events --wait 与 queue wait 自己决定等待时长。停服时收走正在等事件的进程。
func (s source) run(ctx context.Context, args []string, input string) (reply, error) {
	cmd := kit.Command(s.dir, "", append(args, "--json")...)
	if len(args) >= 2 && args[1] == "status" {
		kit.RemoveEnv(cmd, "AIGIT_IN_PLUGIN_STATUS")
		if args[0] != "dispatch" || len(args) != 2 {
			cmd.Env = append(cmd.Env, "AIGIT_IN_PLUGIN_STATUS=1")
		}
	}
	var out, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &out, &stderr
	if input != "" {
		cmd.Stdin = strings.NewReader(input)
	}
	proc, err := kit.StartGroup(cmd)
	what := "aigit " + strings.Join(args, " ")
	if err != nil {
		return reply{}, fmt.Errorf("%s：%w", what, err)
	}
	defer proc.Close()
	select {
	case <-ctx.Done():
		_ = proc.Finish(0)
		if ctx.Err() == context.DeadlineExceeded {
			return reply{}, fmt.Errorf("%s：超过 10 秒没结束，停掉了", what)
		}
		return reply{}, ctx.Err()
	case <-proc.Done():
		state, err := proc.Wait()
		if err != nil {
			return reply{}, err
		}
		value, _ := decodeObject(out.Bytes())
		return reply{value, state.Success() && value != nil && value["ok"] != false, strings.TrimSpace(stderr.String())}, nil
	}
}

func (s source) command(args []string, input string) (reply, error) {
	ctx, cancel := context.WithTimeout(s.ctx, 10*time.Second)
	defer cancel()
	return s.run(ctx, args, input)
}

func (s source) query(input string, args ...string) result {
	r, err := s.command(args, input)
	if err != nil {
		return result{err: err}
	}
	return r.checked(args)
}

func (s source) ask(args ...string) object {
	r, err := s.command(args, "")
	if err != nil {
		return object{"ok": false, "message": err.Error()}
	}
	if r.value == nil {
		return object{"ok": false, "message": r.message()}
	}
	return r.value
}

func (s source) visitEvents(from int64, upto *int64, visit func(object)) error {
	for upto == nil || from < *upto {
		size := int64(1000)
		if upto != nil {
			size = min(size, *upto-from)
		}
		r := s.query("", "events", "--since", decimal(from), "--limit", decimal(size))
		if r.err != nil {
			return r.err
		}
		list, ok := r.value["events"].([]any)
		if !ok {
			return fmt.Errorf("aigit events 缺少 events")
		}
		for _, item := range list {
			e := obj(item)
			seq, ok := integer(e["seq"])
			if !ok || seq <= from {
				return fmt.Errorf("aigit events 缺少后续事件的 seq")
			}
			if upto != nil && seq > *upto {
				return nil
			}
			from = seq
			visit(e)
		}
		if int64(len(list)) < size {
			break
		}
	}
	return nil
}
