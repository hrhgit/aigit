// Package script 在单独的进程里运行规则脚本。每个规则文件一个引擎，互相看不到。
// 它不决定什么时候运行哪条，也不存东西，都由底座来。
package script

import (
	_ "embed"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"path"
	"regexp"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/dop251/goja"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/match"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	// slice 是一口气最多算多久，等外面结果的时间不算。
	slice = time.Second
	// 调用层数到这么深就当作没有尽头的递归。
	maxDepth = 2000
	// maxValue 是记着的一个值最大多少。
	maxValue = 64 << 10
)

//go:embed prelude.js
var preludeText string

var prelude = goja.MustCompile("", preludeText, true)

// engine 是一个规则文件。只有它自己的那个协程碰 vm。
type engine struct {
	host *Host
	load *pipe.Load
	vm   *goja.Runtime

	flowOp  func(string, string) goja.Value
	flowAPI goja.Value
	rules   []goja.Callable
	loaded  pipe.Loaded
	modules map[string]*goja.Object
	opened  bool // 装载完了，on 不能再用，操作可以用了
	errorOf goja.Callable
	answer  goja.Callable

	values map[string]map[string]string // 记着的值，第一次用到时向底座要
	sets   []pipe.Set                   // 改过还没告诉底座的
	now    *run                         // 正在为哪一次运行算

	mu      sync.Mutex
	queue   []func()
	wake    chan struct{}
	running int  // 还没完的运行
	retired bool // 已经换了新的，做完手上的就收
}

// run 是一条规则处理一条事件。
type run struct {
	n    uint64
	dir  string
	done bool
}

func newEngine(h *Host, load *pipe.Load) *engine {
	return &engine{
		host: h, load: load, vm: goja.New(), modules: map[string]*goja.Object{},
		values: map[string]map[string]string{}, wake: make(chan struct{}, 1),
		loaded: pipe.Loaded{Rules: []pipe.Listen{}, Used: []string{}},
	}
}

// do 排一件事，按先后做。
func (e *engine) do(job func()) {
	e.mu.Lock()
	e.queue = append(e.queue, job)
	e.mu.Unlock()
	select {
	case e.wake <- struct{}{}:
	default:
	}
}

func (e *engine) retire() {
	e.mu.Lock()
	e.retired = true
	e.mu.Unlock()
	e.do(func() {})
}

func (e *engine) loop() {
	for range e.wake {
		for {
			e.mu.Lock()
			if len(e.queue) == 0 {
				over := e.retired && e.running == 0
				e.mu.Unlock()
				if over {
					return
				}
				break
			}
			job := e.queue[0]
			e.queue = e.queue[1:]
			e.mu.Unlock()
			job()
		}
	}
}

// enter 进到脚本里算一段，算太久就打断。
func (e *engine) enter(r *run, n uint64, work func() error) error {
	e.now = r
	leave := e.host.watch.enter(e.load.File, n, func() { e.vm.Interrupt("") })
	err := work()
	leave()
	e.vm.ClearInterrupt()
	e.now = nil
	return err
}

// start 装好能用的函数，跑一遍文件，收下里面登记的规则。
func (e *engine) start(n uint64) error {
	e.vm.SetMaxCallStackSize(maxDepth)
	e.vm.SetFieldNameMapper(goja.UncapFieldNameMapper())
	err := e.enter(nil, n, func() error {
		if err := e.prepare(); err != nil {
			return err
		}
		_, err := e.require(e.load.Main)
		return err
	})
	e.opened = true
	if err != nil {
		return errors.New(e.explain(err))
	}
	seen := map[string]bool{}
	for _, r := range e.loaded.Rules {
		if r.Name != "" && seen[r.Name] {
			return fmt.Errorf("%s:%d 有两条规则都叫 %s", e.load.Main, r.Line, r.Name)
		}
		seen[r.Name] = true
	}
	return nil
}

func (e *engine) prepare() error {
	made, err := e.vm.RunProgram(prelude)
	if err != nil {
		return err
	}
	setup, _ := goja.AssertFunction(made)
	given := e.vm.NewObject()
	for name, value := range map[string]any{
		"name": e.load.Name, "ops": e.load.Ops, "op": e.op, "run": e.command, "log": e.log,
		"get": e.get, "set": e.set, "config": e.config,
	} {
		if err := given.Set(name, value); err != nil {
			return err
		}
	}
	if e.flowOp != nil {
		if err := given.Set("step", e.flowOp); err != nil {
			return err
		}
	}
	tools, err := setup(goja.Undefined(), e.vm.GlobalObject(), given)
	if err != nil {
		return err
	}
	e.errorOf, _ = goja.AssertFunction(tools.ToObject(e.vm).Get("error"))
	e.answer, _ = goja.AssertFunction(tools.ToObject(e.vm).Get("answer"))
	e.flowAPI = tools.ToObject(e.vm).Get("flowAPI")
	if err := e.vm.Set("flow", e.flow); err != nil {
		return err
	}
	return e.vm.Set("on", e.on)
}

// require 运行一个文件，给出它的 module.exports。同一个只运行一次。
func (e *engine) require(name string) (*goja.Object, error) {
	if m := e.modules[name]; m != nil {
		return m, nil
	}
	text, ok := e.load.Files[name]
	if !ok {
		return nil, fmt.Errorf("找不到 %s。只能引同目录的文件，不能引 npm 包", name)
	}
	e.loaded.Used = append(e.loaded.Used, name)
	module, exports := e.vm.NewObject(), e.vm.NewObject()
	e.modules[name] = module
	if err := module.Set("exports", exports); err != nil {
		return nil, err
	}
	if path.Ext(name) == ".json" {
		text = "module.exports = " + text
	}
	// 包在第一行里，行号不变。
	code, err := goja.Compile(name, "(function (exports, require, module) {"+text+"\n})", true)
	if err != nil {
		return nil, err
	}
	made, err := e.vm.RunProgram(code)
	if err != nil {
		return nil, err
	}
	body, _ := goja.AssertFunction(made)
	beside := func(call goja.FunctionCall) goja.Value {
		want := call.Argument(0).String()
		if !strings.HasPrefix(want, "./") && !strings.HasPrefix(want, "../") {
			panic(e.vm.NewTypeError("不能引 %s。只能引同目录的文件，写成 ./名字", want))
		}
		file := path.Join(path.Dir(name), want)
		if _, ok := e.load.Files[file]; !ok {
			file += ".js"
		}
		m, err := e.require(file)
		if err != nil {
			if thrown, ok := errors.AsType[*goja.Exception](err); ok {
				panic(thrown.Value())
			}
			panic(e.vm.NewTypeError("%s", err.Error()))
		}
		return m.Get("exports")
	}
	_, err = body(goja.Undefined(), exports, e.vm.ToValue(beside), module)
	return module, err
}

// on 登记一条规则：on(条件, [选项], 函数)。
func (e *engine) on(call goja.FunctionCall) goja.Value {
	wrong := func(format string, args ...any) { panic(e.vm.NewTypeError(append([]any{format}, args...)...)) }
	if e.opened {
		wrong("on 要写在最外面，不能在规则运行时再加")
	}
	options := goja.Value(goja.Undefined())
	body := call.Argument(1)
	if len(call.Arguments) > 2 {
		options, body = body, call.Argument(2)
	}
	fn, ok := goja.AssertFunction(body)
	if !ok {
		wrong("on 的最后一项要是函数")
	}
	condition, err := e.json(call.Argument(0))
	if err != nil || len(condition) == 0 || condition[0] != '{' {
		wrong("on 的第一项要是条件，例如 { type: \"tool.ask\" }")
	}
	m, err := match.Parse(condition)
	if err != nil {
		wrong("%s", kit.AsError(err).Message)
	}
	var given struct {
		Answer  *bool    `json:"answer"`
		Timeout float64  `json:"timeout"`
		Want    []string `json:"want"`
		Nested  bool     `json:"nested"`
		Name    string   `json:"name"`
	}
	if text, err := e.json(options); err != nil {
		wrong("选项写错了：%v", err)
	} else if len(text) > 0 {
		if err := json.Unmarshal(text, &given, json.RejectUnknownMembers(true)); err != nil {
			wrong("选项写错了，能写 answer、timeout、want、nested、name：%v", err)
		}
	}
	if !regexp.MustCompile(`^[\p{L}\p{N}_.-]{0,60}$`).MatchString(given.Name) {
		wrong("规则的名字只能用文字、数字、下划线、点和横线")
	}
	// 这两种事件本来就是来问的。
	asks := len(m.Type) > 0 && !slices.ContainsFunc(m.Type, func(t string) bool { return t != "tool.ask" && t != "message.check" })
	line := 0
	for _, frame := range e.vm.CaptureCallStack(0, nil) {
		if p := frame.Position(); p.Line > 0 && frame.SrcName() == e.load.Main {
			line = p.Line
			break
		}
	}
	e.rules = append(e.rules, fn)
	e.loaded.Rules = append(e.loaded.Rules, pipe.Listen{
		Name: given.Name, Line: line, Match: condition, Timeout: given.Timeout, Want: given.Want, Nested: given.Nested,
		Answer: given.Answer == nil && asks || given.Answer != nil && *given.Answer,
	})
	return goja.Undefined()
}

func (e *engine) json(v goja.Value) ([]byte, error) {
	if goja.IsUndefined(v) || goja.IsNull(v) {
		return nil, nil
	}
	object, ok := v.(*goja.Object)
	if !ok {
		return nil, errors.New("要写成 {…}")
	}
	return object.MarshalJSON()
}

// fire 让一条规则处理一条事件。返回 Promise 的等它有结果再回。
func (e *engine) fire(n uint64, at int, event jsontext.Value) {
	var where struct {
		Dir string `json:"dir"`
	}
	r := &run{n: n}
	if err := json.Unmarshal(event, &where); err != nil || at >= len(e.rules) {
		e.finish(r, nil, errors.New("没有这条规则，或事件读不出来"))
		return
	}
	r.dir = where.Dir
	var got goja.Value
	err := e.enter(r, n, func() error {
		parse, _ := goja.AssertFunction(e.vm.GlobalObject().Get("JSON").ToObject(e.vm).Get("parse"))
		arg, err := parse(goja.Undefined(), e.vm.ToValue(string(event)))
		if err != nil {
			return err
		}
		if e.loaded.Rules[at].Flow != "" {
			if !e.load.Dry {
				return errors.New("流程只能按步骤运行")
			}
			got, err = e.rules[at](goja.Undefined(), e.flowAPI, arg)
		} else {
			got, err = e.rules[at](goja.Undefined(), arg)
		}
		if err != nil {
			return err
		}
		promise, ok := got.Export().(*goja.Promise)
		if !ok {
			return nil
		}
		if promise.State() != goja.PromiseStatePending {
			got, err = settled(promise)
			return err
		}
		then, _ := goja.AssertFunction(got.ToObject(e.vm).Get("then"))
		settle := func(bool) func(goja.FunctionCall) goja.Value {
			return func(goja.FunctionCall) goja.Value {
				v, err := settled(promise)
				e.finish(r, v, err)
				return goja.Undefined()
			}
		}
		_, err = then(got, e.vm.ToValue(settle(true)), e.vm.ToValue(settle(false)))
		got = nil
		return err
	})
	if err != nil || got != nil {
		e.finish(r, got, err)
	}
}

// rejected 是 Promise 里抛出的值。
type rejected struct{ value goja.Value }

func (rejected) Error() string { return "rejected" }

func settled(p *goja.Promise) (goja.Value, error) {
	if p.State() == goja.PromiseStateRejected {
		return nil, rejected{p.Result()}
	}
	return p.Result(), nil
}

// finish 把一次运行的结果和它改过的值一起交回去。
func (e *engine) finish(r *run, v goja.Value, err error) {
	if r.done {
		return
	}
	r.done = true
	up := pipe.Up{N: r.n, File: e.load.File}
	if err == nil && v != nil {
		var text goja.Value
		if text, err = e.answer(goja.Undefined(), v); err == nil && text.String() != "" {
			up.Reply = jsontext.Value(text.String())
		}
	}
	if err != nil {
		up.Error = e.explain(err)
	}
	up.State, e.sets = e.sets, nil
	e.host.send(up)
	e.mu.Lock()
	e.running--
	e.mu.Unlock()
}

var frame = regexp.MustCompile(`\(?([^\s()]+\.js(?:on)?):(\d+):\d+`)

// explain 写明出了什么错、在哪一行。
func (e *engine) explain(err error) string {
	var value goja.Value
	if thrown, ok := errors.AsType[rejected](err); ok {
		value = thrown.value
	} else if thrown, ok := errors.AsType[*goja.Exception](err); ok {
		value = thrown.Value()
	}
	if _, ok := errors.AsType[*goja.InterruptedError](err); ok {
		return withLine(fmt.Sprintf("一口气算了超过 %s，打断了", slice), err.Error())
	}
	if _, ok := errors.AsType[*goja.StackOverflowError](err); ok {
		return withLine("函数一直在调自己，停不下来", err.Error())
	}
	if wrong, ok := errors.AsType[*goja.CompilerSyntaxError](err); ok {
		p := wrong.File.Position(wrong.Offset)
		if last := strings.Count(strings.TrimSpace(e.load.Files[p.Filename]), "\n") + 1; p.Line > last {
			return fmt.Sprintf("%s:%d 到文件末尾还没写完，多半少了括号", p.Filename, last)
		}
		return fmt.Sprintf("%s:%d %s", p.Filename, p.Line, wrong.Message)
	}
	if value == nil {
		return err.Error()
	}
	stack := ""
	if object, ok := value.(*goja.Object); ok {
		if s := object.Get("stack"); s != nil {
			stack = s.String()
		}
	}
	return withLine(value.String(), stack)
}

// withLine 在前面写上出错的那一行。
func withLine(text, stack string) string {
	if at := frame.FindStringSubmatch(stack); at != nil {
		return at[1] + ":" + at[2] + " " + text
	}
	return text
}
