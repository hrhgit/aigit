package script

import (
	"bytes"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"time"

	"github.com/dop251/goja"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 脚本里能调的函数。要等外面结果的都给 Promise。

const (
	maxOutput = 1 << 20
	runWait   = time.Minute
)

// promise 给一个 Promise，work 在别的协程里做，做完回到引擎里给结果。
func (e *engine) promise(work func(dir string) (jsontext.Value, *kit.Error)) goja.Value {
	if !e.opened || e.now == nil {
		panic(e.vm.NewTypeError("这个函数只能在规则运行时用"))
	}
	r := e.now
	p, resolve, reject := e.vm.NewPromise()
	e.mu.Lock()
	e.running++ // 换了新的文件，也要等它回来
	e.mu.Unlock()
	go func() {
		data, problem := work(r.dir)
		e.do(func() {
			err := e.enter(r, r.n, func() error {
				if problem == nil {
					return resolve(string(data))
				}
				made, err := e.errorOf(goja.Undefined(), e.vm.ToValue(problem.Code), e.vm.ToValue(problem.Message))
				if err != nil {
					return err
				}
				return reject(made)
			})
			if err != nil {
				e.finish(r, nil, err)
			}
			e.mu.Lock()
			e.running--
			e.mu.Unlock()
		})
	}()
	return e.vm.ToValue(p)
}

// op 让底座做一个操作。
func (e *engine) op(name, args string) goja.Value {
	return e.promise(func(dir string) (jsontext.Value, *kit.Error) {
		return e.host.call(pipe.Up{Op: name, Cwd: dir, Args: jsontext.Value(args), File: e.load.File})
	})
}

// command 运行一条命令。
func (e *engine) command(given string) goja.Value {
	var c struct {
		Command []string `json:"command"`
		Dir     string   `json:"dir"`
		Input   string   `json:"input"`
		Timeout string   `json:"timeout"`
	}
	if err := json.Unmarshal([]byte(given), &c, json.RejectUnknownMembers(true)); err != nil {
		panic(e.vm.NewTypeError("run 的选项写错了，能写 dir、input、timeout"))
	}
	limit := runWait
	if c.Timeout != "" {
		var err error
		if limit, err = time.ParseDuration(c.Timeout); err != nil {
			panic(e.vm.NewTypeError("timeout 写多长时间，例如 30s"))
		}
	}
	if e.load.Dry {
		return e.op("run", given)
	}
	return e.promise(func(dir string) (jsontext.Value, *kit.Error) {
		if c.Dir != "" {
			dir = c.Dir
		}
		cmd := kit.Command(dir, c.Command[0], c.Command[1:]...)
		var out, errs bytes.Buffer
		cmd.Stdin, cmd.Stdout, cmd.Stderr = strings.NewReader(c.Input), &out, &errs
		cmd.WaitDelay = 200 * time.Millisecond
		group, err := kit.StartGroup(cmd)
		if err != nil {
			return nil, kit.AsError(err)
		}
		defer group.Close()
		ctx, cancel := context.WithTimeout(context.Background(), limit)
		defer cancel()
		select {
		case <-group.Done():
		case <-ctx.Done():
			_ = group.Finish(0)
			return nil, kit.AsError(kit.Errorf("timeout", "%s 超过 %s 没做完", c.Command[0], limit))
		}
		state, _ := group.Wait()
		code := kit.ExitCode(state)
		data, err := json.Marshal(map[string]any{
			"ok": code == 0, "code": code, "out": tail(out.Bytes()), "err": tail(errs.Bytes()),
		})
		if err != nil {
			return nil, kit.AsError(err)
		}
		return data, nil
	})
}

// tail 太长时留末尾，报错多半在那里。
func tail(out []byte) string {
	return strings.ToValidUTF8(string(out[max(0, len(out)-maxOutput):]), "�")
}

func (e *engine) log(text string) {
	e.host.send(pipe.Up{File: e.load.File, Log: text})
}

// get 取一个记着的值。一个会话第一次用到时向底座要全部的，以后都在内存里。
func (e *engine) get(of, key string) goja.Value {
	value, ok := e.held(of)[key]
	if !ok {
		return goja.Undefined()
	}
	return e.vm.ToValue(value)
}

func (e *engine) held(of string) map[string]string {
	if held := e.values[of]; held != nil {
		return held
	}
	if !e.opened {
		panic(e.vm.NewTypeError("state 只能在规则运行时用"))
	}
	args, err := json.Marshal(map[string]string{"of": of})
	if err != nil {
		panic(e.vm.NewGoError(err))
	}
	data, problem := e.host.call(pipe.Up{Op: "state", Args: args, File: e.load.File})
	if problem != nil {
		panic(e.vm.NewGoError(problem))
	}
	var all map[string]jsontext.Value
	if err := json.Unmarshal(data, &all); err != nil {
		panic(e.vm.NewGoError(err))
	}
	held := map[string]string{}
	for key, value := range all {
		held[key] = string(value)
	}
	e.values[of] = held
	return held
}

func (e *engine) set(of, key, value string) {
	if len(value) > maxValue {
		panic(e.vm.NewTypeError("%s 太大，一个值最多 64 KB", key))
	}
	held := e.held(of)
	if held[key] = value; value == "null" {
		delete(held, key)
	}
	e.sets = append(e.sets, pipe.Set{Of: of, Key: key, Value: jsontext.Value(value)})
}

// config 读自己的设置，没设是 undefined。
func (e *engine) config(key string) goja.Value {
	g := &kit.Git{CommonDir: e.load.Repo, GitDir: e.load.Repo, WorkTree: e.load.Dir}
	value, err := g.Config(e.load.Config + key)
	if err != nil {
		panic(e.vm.NewGoError(err))
	}
	if value == nil {
		return goja.Undefined()
	}
	return e.vm.ToValue(*value)
}
