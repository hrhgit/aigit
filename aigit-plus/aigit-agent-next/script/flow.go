package script

import (
	"encoding/json/jsontext"
	"errors"
	"math/rand/v2"
	"time"

	"github.com/dop251/goja"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
)

// flow 和 on 共用条件、名字和行号。流程只能听，不能让宿主等它。
func (e *engine) flow(call goja.FunctionCall) goja.Value {
	name := call.Argument(0).String()
	if name == "" || len(call.Arguments) < 3 || len(call.Arguments) > 4 {
		panic(e.vm.NewTypeError("flow 要写名字、条件和函数"))
	}
	options := map[string]any{"name": name, "answer": false}
	mode := "ignore"
	if len(call.Arguments) == 4 {
		opt := call.Argument(2).ToObject(e.vm)
		for _, key := range opt.Keys() {
			switch key {
			case "nested", "want":
				options[key] = opt.Get(key).Export()
			case "mode":
				mode = opt.Get(key).String()
			default:
				panic(e.vm.NewTypeError("流程没有选项 %s", key))
			}
		}
	}
	if mode != "ignore" && mode != "queue" && mode != "replace" {
		panic(e.vm.NewTypeError("mode 只能写 ignore、queue 或 replace"))
	}
	// 流程里的 tag 和 start 写法一致，送到共同的条件解析器前展开成 tags。
	condition := call.Argument(1)
	if fields, ok := condition.Export().(map[string]any); ok {
		if tag, hasTag := fields["tag"]; hasTag {
			if _, both := fields["tags"]; both {
				panic(e.vm.NewTypeError("tag 和 tags 只写一个"))
			}
			delete(fields, "tag")
			fields["tags"] = tag
			condition = e.vm.ToValue(fields)
		}
	}
	e.on(goja.FunctionCall{Arguments: []goja.Value{condition, e.vm.ToValue(options), call.Arguments[len(call.Arguments)-1]}})
	e.loaded.Rules[len(e.rules)-1].Flow = mode
	return goja.Undefined()
}

// replay 使用全新的引擎，连顶层和引入的模块也拿不到普通动作。
func (h *Host) replay(d pipe.Down) {
	f := d.Flow
	e := newEngine(h, &f.Source)
	now := time.UnixMilli(f.At)
	e.vm.SetTimeSource(func() time.Time { return now })
	e.vm.SetRandSource(rand.New(rand.NewPCG(f.Seed, uint64(f.At))).Float64)
	up := pipe.Up{N: d.N, File: f.Source.File}
	type pending struct{ resolve, reject func(any) error }
	var calls []pending
	e.flowOp = func(op, args string) goja.Value {
		if e.now == nil {
			panic(e.vm.NewTypeError("只能在流程里做操作"))
		}
		p, resolve, reject := e.vm.NewPromise()
		calls = append(calls, pending{resolve, reject})
		up.Steps = append(up.Steps, pipe.Action{Op: op, Args: jsontext.Value(args)})
		return e.vm.ToValue(p)
	}
	if err := e.start(d.N); err != nil {
		up.Error = err.Error()
		h.send(up)
		return
	}
	err := e.enter(&run{n: d.N}, d.N, func() error {
		var body goja.Callable
		for i, l := range e.loaded.Rules {
			if l.Flow != "" && l.Name == f.Name {
				body = e.rules[i]
			}
		}
		if body == nil {
			return errors.New("存下的脚本里找不到流程 " + f.Name)
		}
		parse, _ := goja.AssertFunction(e.vm.Get("JSON").ToObject(e.vm).Get("parse"))
		arg, err := parse(goja.Undefined(), e.vm.ToValue(string(d.Event)))
		if err != nil {
			return err
		}
		got, err := body(goja.Undefined(), e.flowAPI, arg)
		if err != nil {
			return err
		}
		for _, result := range f.Results {
			if result.Index < 0 || result.Index >= len(calls) {
				return errors.New("重跑时调用的顺序变了")
			}
			now = time.UnixMilli(result.At)
			call := calls[result.Index]
			if result.Code == "" {
				err = call.resolve(string(result.Data))
			} else {
				var problem goja.Value
				problem, err = e.errorOf(goja.Undefined(), e.vm.ToValue(result.Code), e.vm.ToValue(result.Message))
				if err == nil {
					err = call.reject(problem)
				}
			}
			if err != nil {
				return err
			}
		}
		up.Finished = true
		if p, ok := got.Export().(*goja.Promise); ok {
			up.Finished = p.State() != goja.PromiseStatePending
			if up.Finished {
				_, err = settled(p)
			}
		}
		return err
	})
	if err != nil {
		up.Error = e.explain(err)
	}
	h.send(up)
}
