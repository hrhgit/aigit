// Package session 记着每个会话此刻的样子，按宿主报来的动静往前走，补上宿主没报的结束。
// 这里全是纯计算，不读写文件，所以同样的输入总得到同样的事件，重试时才对得上。
package session

import (
	"fmt"
	"maps"
	"slices"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
)

// Phase 是会话在做什么。
type Phase string

// 会话的几种样子。
const (
	Busy    Phase = "busy"
	Waiting Phase = "waiting"
	Idle    Phase = "idle"
	Ended   Phase = "ended"
)

// Place 是一件事发生的地方。会话中途换了仓库，补上的结束仍记在开始的地方。
type Place struct {
	Repo string `json:"repo"`
	Dir  string `json:"dir"`
	Cwd  string `json:"cwd"`
}

// Open 是开始了还没结束的一件事。
type Open struct {
	Place Place         `json:"place"`
	Actor *string       `json:"actor"`
	Turn  *string       `json:"turn"`
	At    int64         `json:"at"`
	Tool  *event.Tool   `json:"tool,omitzero"`
	Task  *event.Tasked `json:"task,omitzero"`
	Acted *event.Acted  `json:"acted,omitzero"`
	// Other 跟着 actor 记它实际动过手的独立工作目录。
	Other  []Place `json:"other,omitzero"`
	Worker string  `json:"worker,omitzero"`
	// Missing 是宿主上次说后台已经没有它了，还在等它的结果。
	Missing bool `json:"missing,omitzero"`
	// Pushed 是连着让这个子 agent 接着做了几次。
	Pushed int `json:"pushed,omitzero"`
}

// State 是一个会话。
type State struct {
	Run         string            `json:"run,omitzero"`
	LaunchError string            `json:"launch_error,omitzero"`
	Exit        *int              `json:"exit,omitzero"`
	StartRepo   string            `json:"start_repo,omitzero"` // 限制并发的是发起启动的仓库
	StartedBy   string            `json:"started_by,omitzero"` // 由哪个脚本启动
	Tags        map[string]string `json:"tags,omitzero"`
	Launching   bool              `json:"launching,omitzero"` // 首帧先于宿主的第一条请求通知到达
	Managed     bool              `json:"managed,omitzero"`
	Session     string            `json:"session"`
	Phase       Phase             `json:"phase"`
	Place       Place             `json:"place"`
	PID         int               `json:"pid"`
	Model       *string           `json:"model"`
	Turn        *string           `json:"turn"`
	// Ending 是这一轮已经报过要停下，正在问要不要接着做。
	Ending bool `json:"ending"`
	// Pushed 是用户上次发话以后，连着让它接着做了几次。
	Pushed int `json:"pushed,omitzero"`
	// Halted 是被人或额度停下的，用户再发话之前不从外面叫醒它。
	Halted  bool            `json:"halted,omitzero"`
	IdleAt  int64           `json:"idle_at,omitzero"` // 什么时候闲下来的
	Address host.Address    `json:"address,omitzero"` // 从外面找它要用的
	Started int64           `json:"started"`
	Last    int64           `json:"last"`
	Tools   map[string]Open `json:"tools"`
	Tasks   map[string]Open `json:"tasks"`
	Actors  map[string]Open `json:"actors"`
	Done    []Done          `json:"done"`
}

// Done 是处理过的一次 hook，重试时照它接着办，不重算。
type Done struct {
	ID   string `json:"id"`
	Asks []Ref  `json:"asks"` // 要问插件的，或问完还要接着走的
	Made []Ref  `json:"made"` // 这次一共产生的，重试时用来认哪句话到了时候

	Finished bool `json:"finished"`
	// Stayed 是主会话要停下时让它接着做了。
	Stayed bool `json:"stayed,omitzero"`
}

// Ref 指向一条存下的事件。
type Ref struct {
	Repo string `json:"repo"`
	ID   string `json:"id"`
}

const keepDone = 16

// MaxPushes 是因为有话要办，最多连着让它接着做几次。再有就留到用户下次发话。
const MaxPushes = 3

// restful 是歇了这么久以后再收到的话算新的一串。
const restful = time.Minute

// Rested 看会话是不是已经歇够了，歇够了就重新数。一直没人管的会话也要能接着收话。
func (st *State) Rested(at int64) bool {
	if st.Phase != Idle || st.Pushed == 0 || at-st.IdleAt < restful.Milliseconds() {
		return false
	}
	st.Pushed = 0
	return true
}

// follows 是问完以后状态还要接着走的事件。
func follows(t event.Type) bool {
	return t == event.ToolAsk || t == event.TurnEnd || t == event.ActorEnd
}

// New 是还没见过的会话。
func New(name string) *State { return &State{Session: name, Phase: Ended} }

// step 是一次处理：在状态上往前走，攒下要存的事件。
type step struct {
	*State
	id    string
	at    int64
	place Place
	out   []*event.Event
}

func (s *step) emit(e *event.Event) *event.Event {
	e.Tags = maps.Clone(s.Tags)
	if e.Cause == nil && s.StartedBy != "" {
		e.Cause = event.Ptr(s.StartedBy)
	}
	e.V, e.At, e.Session = event.Version, s.at, s.Session
	e.ID = fmt.Sprintf("%s.%d", s.id, len(s.out))
	if e.Repo == "" {
		e.Repo, e.Dir, e.Cwd = s.place.Repo, s.place.Dir, s.place.Cwd
	}
	if e.Turn == nil {
		e.Turn = s.Turn
	}
	if e.Can == nil {
		e.Can = []string{}
	}
	s.out = append(s.out, e)
	return e
}

// guess 补一条宿主没报的结束，记在它开始的地方。
func (s *step) guess(t event.Type, data any, from Open) {
	s.emit(&event.Event{
		Type: t, Data: data, Actor: from.Actor, Worker: from.Worker, Turn: from.Turn, Inferred: true,
		Repo: from.Place.Repo, Dir: from.Place.Dir, Cwd: from.Place.Cwd,
	})
}

// Hook 处理一次 hook，给出要存的事件。id 是这次 hook 的编号，重试时不变。
// late 是当时没连上底座、事后补记的，不再问谁。比已知的还早时连状态也不动。
func (st *State) Hook(id string, at int64, place Place, r *host.Report, late bool) []*event.Event {
	s := &step{State: st, id: id, at: at, place: place}
	if s.Tools == nil {
		s.Tools, s.Tasks, s.Actors = map[string]Open{}, map[string]Open{}, map[string]Open{}
	}
	done := Done{ID: id, Finished: true}
	for _, e := range r.Events {
		e.Turn, e.Big = r.Turn, r.Big
		if late {
			e.Late, e.Can = true, nil
		}
		if late && at < st.Last {
			s.emit(e)
			continue
		}
		s.arrive(e, r)
		if e.ID == "" {
			continue // 重复的通知，没有记
		}
		follow := follows(e.Type) && (late || !e.Late)
		if follow {
			done.Finished = false
		}
		if follow || len(e.Can) > 0 && !e.Late {
			done.Asks = append(done.Asks, Ref{e.Repo, e.ID})
		}
	}
	for _, e := range s.out {
		done.Made = append(done.Made, Ref{e.Repo, e.ID})
	}
	st.Done = append(st.Done, done)
	for i := 0; i < len(st.Done) && len(st.Done) > keepDone; {
		if st.Done[i].Finished {
			st.Done = slices.Delete(st.Done, i, i+1)
		} else {
			i++
		}
	}
	return s.out
}

// Seen 看这次 hook 是不是处理过了。
func (st *State) Seen(id string) *Done {
	i := slices.IndexFunc(st.Done, func(d Done) bool { return d.ID == id })
	if i < 0 {
		return nil
	}
	return &st.Done[i]
}

func (s *step) arrive(e *event.Event, r *host.Report) {
	if s.Phase == Ended && e.Type != event.SessionStart {
		// 会话结束以后才到的只作记录。又来了一轮，说明它其实还在。
		if s.Started != 0 && e.Type != event.TurnStart {
			e.Late = true
			s.emit(e)
			return
		}
		s.open("attach", r, true)
		// 中途才看到，多半正在一轮里，等它报停下才算闲着。
		if e.Actor == nil && (e.Tool() != nil || e.Type == event.TurnStep) {
			s.Phase = Busy
		}
	}
	if r.ActorWorker == "" {
		s.Place = s.place
	}
	s.Last = s.at
	if r.Address != nil {
		s.Address = r.Address
	}
	if r.PID != 0 {
		s.PID = r.PID
	}
	if r.Model != nil {
		s.Model = r.Model
	}
	// 启动命令已经记了原话，后到的通知补上真正的回合号，不能另结一轮。
	if s.Launching && e.Actor == nil && !e.Inferred {
		if e.Type == event.SessionStart {
			s.emit(e)
			return
		}
		if e.Type == event.TurnStart {
			s.Turn = nil
			e.Confirms = true
		}
		s.Launching = false
	}
	switch d := e.Data.(type) {
	case event.Started:
		if d.Source == "compact" && s.Phase != Ended {
			s.emit(e)
			return
		}
		if d.Source != "compact" && s.Phase != Ended {
			s.closeAll(nil)
		}
		s.open(d.Source, r, false)
		s.emit(e)
	case event.Ended:
		s.closeOpen()
		s.emit(e)
		s.Phase, s.Turn = Ended, nil
	case event.Asked:
		if d.By == event.ByUser {
			s.Pushed = 0
		} else if d.By == event.BySay {
			s.Pushed++
		}
		s.Halted = false
		if s.Turn != nil && r.Turn != nil && *s.Turn == *r.Turn {
			// 话插进正在做的这一轮，没有另开一轮。
			s.Phase, s.Ending, e.Type = Busy, false, event.TurnAdd
			s.emit(e)
			return
		}
		if s.Turn != nil {
			s.closeTurn()
		}
		s.begin(r.Turn)
		s.emit(e)
	case event.Step:
		if e.Actor == nil && s.Phase == Idle && s.Turn == nil {
			// 已经停下又自己动起来，例如后台的结果回来了。这是新的一轮。
			s.begin(r.Turn)
			e.Type, e.Data = event.TurnStart, event.Asked{By: event.ByUnknown}
			s.emit(e)
			return
		}
		s.active(e)
		for _, call := range r.Settled {
			s.closeTool(call)
		}
		s.emit(e)
	case event.Tool:
		// 停下以后才到的结果不说明它又忙起来了。
		if e.Type != event.ToolEnd || s.Phase != Idle {
			s.active(e)
		}
		s.actorWork(e)
		s.tool(e, d)
	case event.Tasked:
		s.task(e, d)
	case event.Acted:
		if e.Type == event.ActorStart {
			d.Parent = nil
			s.Actors[*e.Actor] = Open{Place: s.place, Actor: e.Actor, Turn: s.Turn, At: s.at, Acted: &d, Worker: r.ActorWorker}
		} else {
			s.closeTools(e.Actor)
			if s.Actors[*e.Actor].Pushed >= MaxPushes {
				e.Can = nil
			}
		}
		s.emit(e)
	case event.Turned:
		s.closeTools(nil)
		s.settle(r.Running)
		if s.Turn == nil && s.Phase == Idle {
			return // 已经停下了，又报一次
		}
		if s.Pushed >= MaxPushes {
			e.Can = nil
		}
		s.Ending, s.Halted = true, r.Halted
		s.emit(e)
	case event.Waiting:
		if e.Actor == nil {
			s.Phase = Waiting
		}
		s.emit(e)
	default:
		s.emit(e)
	}
}

func (s *step) actorWork(e *event.Event) {
	if e.Actor == nil || e.Late {
		return
	}
	a, ok := s.Actors[*e.Actor]
	if !ok || a.Worker == "" || a.Place.Dir == s.place.Dir {
		return
	}
	e.Worker = a.Worker
	if e.Type != event.ToolAsk && !slices.ContainsFunc(a.Other, func(p Place) bool { return p.Dir == s.place.Dir }) {
		a.Other = append(a.Other, s.place)
		s.Actors[*e.Actor] = a
	}
}

func (s *step) closeActorPlaces(a Open, d event.Acted, inferred bool) {
	for _, p := range a.Other {
		s.emit(&event.Event{Type: event.ActorEnd, Actor: a.Actor, Worker: a.Worker, Data: d,
			Repo: p.Repo, Dir: p.Dir, Cwd: p.Cwd, Inferred: inferred})
	}
}

// begin 开始一轮。宿主没给编号时用这次 hook 的。
func (s *step) begin(turn *string) {
	s.Turn, s.Phase, s.Ending = turn, Busy, false
	if s.Turn == nil {
		s.Turn = event.Ptr(s.id)
	}
}

// active 说主 agent 正在干活。子 agent 的动静不算，主会话可能早就停下了。
func (s *step) active(e *event.Event) {
	if e.Actor == nil {
		s.Phase = Busy
	}
}

func (s *step) open(source string, r *host.Report, inferred bool) {
	if s.Phase == Ended {
		s.Started = s.at
	}
	s.Place, s.Phase, s.IdleAt = s.place, Idle, s.at
	s.Pushed, s.Halted = 0, false
	if inferred {
		s.emit(&event.Event{Type: event.SessionStart, Data: event.Started{Source: source, Model: r.Model}, Inferred: true})
	}
}

func (s *step) tool(e *event.Event, t event.Tool) {
	if e.Type == event.ToolEnd && t.Call != nil {
		if from, ok := s.Tools[*t.Call]; ok {
			t.Asked = from.Tool.Asked
			e.Data = t
			delete(s.Tools, *t.Call)
		}
	}
	s.emit(e)
}

func (s *step) task(e *event.Event, t event.Tasked) {
	if e.Type == event.TaskStart {
		s.Tasks[t.Task] = Open{Place: s.place, Actor: e.Actor, Turn: s.Turn, At: s.at, Task: &t}
		s.emit(e)
		return
	}
	// 同一个任务宿主可能通知几次，只算第一次。
	from, ok := s.Tasks[t.Task]
	if !ok {
		return
	}
	t.Kind, t.Call = from.Task.Kind, from.Task.Call
	delete(s.Tasks, t.Task)
	e.Data, e.Actor, e.Turn = t, from.Actor, from.Turn
	e.Repo, e.Dir, e.Cwd = from.Place.Repo, from.Place.Dir, from.Place.Cwd
	s.emit(e)
}

// settle 核对宿主说还在跑的任务。不见了的先等一轮，它的结果多半马上就到。
func (s *step) settle(running []string) {
	if running == nil {
		return
	}
	for _, id := range slices.Sorted(maps.Keys(s.Tasks)) {
		task := s.Tasks[id]
		switch {
		case slices.Contains(running, id):
			task.Missing = false
			s.Tasks[id] = task
		case task.Missing:
			s.closeTask(id, event.Unknown)
		default:
			task.Missing = true
			s.Tasks[id] = task
		}
	}
}

func (s *step) closeTool(call string) {
	if from, ok := s.Tools[call]; ok {
		t := *from.Tool
		t.Outcome = event.Ptr(event.Unknown)
		delete(s.Tools, call)
		s.guess(event.ToolEnd, t, from)
	}
}

func (s *step) closeTools(actor *string) {
	for _, call := range slices.Sorted(maps.Keys(s.Tools)) {
		if of := s.Tools[call].Actor; of == actor || of != nil && actor != nil && *of == *actor {
			s.closeTool(call)
		}
	}
}

func (s *step) closeTask(id string, outcome event.Outcome) {
	from := s.Tasks[id]
	t := *from.Task
	t.Outcome = &outcome
	delete(s.Tasks, id)
	s.guess(event.TaskEnd, t, from)
}

func (s *step) closeTurn() {
	s.closeTools(nil)
	if !s.Ending {
		s.guess(event.TurnEnd, event.Turned{Outcome: event.Unknown}, Open{Place: s.Place, Turn: s.Turn})
	}
	s.Turn, s.Ending, s.Launching = nil, false, false
}

// closeOpen 结束还开着的工具、子 agent、任务和回合。
func (s *step) closeOpen() {
	for _, call := range slices.Sorted(maps.Keys(s.Tools)) {
		s.closeTool(call)
	}
	for _, id := range slices.Sorted(maps.Keys(s.Actors)) {
		from := s.Actors[id]
		acted := *from.Acted
		acted.Outcome = event.Ptr(event.Unknown)
		delete(s.Actors, id)
		s.guess(event.ActorEnd, acted, from)
		s.closeActorPlaces(from, acted, true)
	}
	for _, id := range slices.Sorted(maps.Keys(s.Tasks)) {
		s.closeTask(id, event.Unknown)
	}
	if s.Turn != nil {
		s.closeTurn()
	}
}

func (s *step) closeAll(reason *string) {
	s.closeOpen()
	s.guess(event.SessionEnd, event.Ended{Outcome: event.Unknown, Reason: reason}, Open{Place: s.Place})
	s.Phase, s.Turn = Ended, nil
}

// Gone 在宿主进程没了时补上全部结束。
func (st *State) Gone(id string, at int64) []*event.Event {
	s := &step{State: st, id: id, at: at, place: st.Place}
	s.Last = at
	s.closeAll(event.Ptr("process_gone"))
	return s.out
}

// rest 是主会话这一轮停下了。
func (s *step) rest(background *bool) {
	s.Turn, s.Phase, s.IdleAt = nil, Idle, s.at
	s.emit(&event.Event{Type: event.SessionIdle, Data: event.Idled{Background: background}})
}

// Unheard 是让它接着做的那句话没能写给宿主，它其实停下了。之后又有动静的不算。
func (st *State) Unheard(id string, at int64) []*event.Event {
	done := st.Seen(id)
	if done == nil || !done.Stayed || st.Phase != Busy || st.Done[len(st.Done)-1].ID != id {
		return nil
	}
	done.Stayed = false
	st.Pushed--
	s := &step{State: st, id: id + ".unheard", at: at, place: st.Place}
	s.rest(nil)
	return s.out
}

// Verdict 是问完之后的结果。
type Verdict struct {
	Denied   bool
	Continue bool
	Tool     *event.Tool // 改写后的工具内容
}

// After 按问完的结果接着走：放行的工具开始，没被留下的回合和子 agent 真正结束。
func (st *State) After(id string, at int64, asked *event.Event, v Verdict) []*event.Event {
	done := st.Seen(id)
	if done == nil || done.Finished {
		return nil
	}
	done.Finished = true
	s := &step{State: st, id: id + ".after", at: at, place: Place{asked.Repo, asked.Dir, asked.Cwd}}
	switch d := asked.Data.(type) {
	case event.Tool:
		if asked.Type != event.ToolAsk || v.Denied {
			return nil
		}
		if v.Tool != nil {
			asked := d.Command
			d = *v.Tool
			d.Asked = asked
		}
		can := slices.DeleteFunc(slices.Clone(asked.Can), func(c string) bool { return c != event.CanText })
		started := &event.Event{Type: event.ToolStart, Actor: asked.Actor, Turn: asked.Turn, Data: d, Can: can, Big: asked.Big, Late: asked.Late}
		s.actorWork(started)
		s.emit(started)
		if d.Call != nil {
			st.Tools[*d.Call] = Open{Place: s.place, Actor: asked.Actor, Worker: started.Worker, Turn: asked.Turn, At: at, Tool: &d}
		}
	case event.Turned:
		if st.Turn != nil && (asked.Turn == nil || *st.Turn != *asked.Turn) {
			return nil // 问的时候用户又发了话，已经是下一轮
		}
		st.Ending = false
		if v.Continue {
			st.Pushed++
			done.Stayed = true
			return nil
		}
		s.rest(d.Background)
	case event.Acted:
		if asked.Type != event.ActorEnd {
			return nil
		}
		if v.Continue {
			if open, ok := st.Actors[*asked.Actor]; ok {
				open.Pushed++
				st.Actors[*asked.Actor] = open
			}
			return nil
		}
		s.closeActorPlaces(st.Actors[*asked.Actor], d, false)
		delete(st.Actors, *asked.Actor)
		// 放在后台的子 agent 同时是一个任务，编号相同。
		if _, ok := st.Tasks[*asked.Actor]; ok {
			s.closeTask(*asked.Actor, event.Normal)
		}
	}
	return s.out
}
