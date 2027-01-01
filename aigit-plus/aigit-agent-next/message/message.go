// Package message 管送给会话的话：什么时候该送、走到了哪一步、几句怎样合成一条。
// 话记在会话名下。这里不认识宿主，也不知道话从哪条路出去。
package message

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"slices"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/match"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// State 是一句话走到了哪一步。
type State string

// 几个状态。Delivered 只说明宿主收下了。
const (
	Waiting   State = "waiting"
	Sending   State = "sending"
	Delivered State = "delivered"
	Unsure    State = "unsure"
	Dropped   State = "dropped"
)

// Over 是不会再变的。
func (s State) Over() bool { return s == Delivered || s == Dropped }

// Need 是要收话的一方做什么。
type Need string

// Act 要它动手，Read 看看就行。
const (
	Read Need = "read"
	Act  Need = "act"
)

// Way 是从哪条路送出去的。
type Way string

// 四条路。前两条随 hook 的回答走，后两条从外面送。
const (
	Text      Way = "text"
	Continue  Way = "continue"
	Wake      Way = "wake"
	Interrupt Way = "interrupt"
)

// Outside 是从外面送的，没有 hook 程序来确认。
func (w Way) Outside() bool { return w == Wake || w == Interrupt }

// 丢弃或没送成的原因。
const (
	Self        = "self"         // 起因就是收件会话自己
	Replaced    = "replaced"     // 同一个键又来了新的
	Recalled    = "recalled"     // 发送者撤回
	Expired     = "expired"      // 过了 until
	Ended       = "ended"        // 会话或子 agent 结束了
	Declined    = "declined"     // 送之前问发送者，它说不用了
	Refused     = "refused"      // 宿主明确没收下
	NoInterrupt = "no_interrupt" // 没能停下手上的一轮，又没给别的时机
	Halted      = "halted"       // 它是被人或额度停下的，留到用户下次发话
	Streak      = "streak"       // 已经连着让它接着做了几次，留到用户下次发话
	Unheard     = "unheard"      // 送出过，没有回音，也查不清，等它下次能带话时再说
)

// 固定的几个时机。
const (
	now  = "interrupt"
	next = "next"
	stop = string(event.TurnEnd)
	idle = "idle"
)

// When 是一个时机：固定的词，或一个条件。
type When struct {
	Word  string
	Match *match.Match
	raw   jsontext.Value
}

// UnmarshalJSON 读一个词或一个条件。
func (w *When) UnmarshalJSON(data []byte) error {
	w.raw = slices.Clone(data)
	if w.raw.Kind() != '"' {
		m, err := match.Parse(data)
		w.Match = m
		return err
	}
	if err := json.Unmarshal(data, &w.Word); err != nil {
		return err
	}
	if !slices.Contains([]string{now, next, stop, idle}, w.Word) {
		return kit.Errorf("when", "没有时机 %s，能写 interrupt、next、turn.end、idle 或一个条件", w.Word)
	}
	return nil
}

// MarshalJSON 写回原样。
func (w When) MarshalJSON() ([]byte, error) { return w.raw, nil }

func word(name string) When {
	data, _ := json.Marshal(name)
	return When{Word: name, raw: data}
}

// Place 是发送者所在的仓库，送之前要问它、走到哪了要告诉它。
type Place struct {
	Repo string `json:"repo"`
	Dir  string `json:"dir"`
}

// Try 是正在送的那一次。随 hook 送的用 hook 的编号，重问时认得出来。
type Try struct {
	ID string `json:"id"`
	At int64  `json:"at"`
}

// Message 是一句话。
type Message struct {
	ID      string  `json:"id"`
	Request string  `json:"request" doc:"发送那次请求的编号，重发时不变"`
	From    string  `json:"from"`
	To      string  `json:"to"`
	Actor   *string `json:"actor"`
	Text    string  `json:"text"`
	When    []When  `json:"when"`
	Need    Need    `json:"need"`
	Wake    bool    `json:"wake"`
	Key     *string `json:"key"`
	Until   *int64  `json:"until"`
	Check   bool    `json:"check,omitzero"`
	Revive  bool    `json:"revive,omitzero" doc:"会话结束了也留着，等它回来"`
	Cause   *string `json:"cause"`
	Origin  Place   `json:"origin"`

	At     int64   `json:"at" doc:"什么时候收下的"`
	State  State   `json:"state"`
	Since  int64   `json:"since" doc:"什么时候到这一步的"`
	Ripe   bool    `json:"ripe" doc:"等的时候到了，一有机会就送"`
	Again  bool    `json:"again,omitzero" doc:"送出过，没有回音。再说时写明，也只随 hook 送"`
	Via    *Way    `json:"via"`
	Reason *string `json:"reason"`
	Detail string  `json:"detail,omitzero" doc:"给人看的说明"`
	Try    *Try    `json:"try"`
	// Gone 是正在送时被撤回、替换或过期的原因，没送成就照它丢掉。
	Gone *string `json:"gone,omitzero"`
	// Steps 是状态变过几次，Told 是其中已经发过事件的。
	Steps int `json:"steps"`
	Told  int `json:"told"`
}

// Usual 是要它动手、又没写时机时的做法。子 agent 停下就结束了，没有闲着的时候。
func Usual(actor bool) []When {
	if actor {
		return []When{word(stop)}
	}
	return []When{word(stop), word(idle)}
}

// Outside 是只有从外面才找得到的时机。
func (w When) Outside() bool { return w.Word == now || w.Word == idle }

// Urgent 是要停下手上的一轮。
func (m *Message) Urgent() bool { return m.wants(now) }

// Patient 去掉停下手上这一轮的要求，留下别的时机。没有别的就给 false。
func (m *Message) Patient() bool {
	m.When = slices.DeleteFunc(slices.Clone(m.When), func(w When) bool { return w.Word == now })
	return len(m.When) > 0
}

// settle 不再停下手上的一轮，改成下一次能带话时说。
func (m *Message) settle() {
	if m.Urgent() && !m.Patient() {
		m.When = []When{word(next)}
	}
}

// Drop 是不送了。
func (m *Message) Drop(reason string) { m.State, m.Reason = Dropped, &reason }

func sameActor(a, b *string) bool { return a == b || a != nil && b != nil && *a == *b }

func (m *Message) wants(name string) bool {
	return slices.ContainsFunc(m.When, func(w When) bool { return w.Word == name })
}

// Moment 是刚发生的事，用来看等的时候到了没有。
type Moment struct {
	Events []*event.Event
	Idle   bool // 主会话现在闲着
}

// ripens 看等的时候到了没有。
func (m *Message) ripens(at Moment) bool {
	return slices.ContainsFunc(m.When, func(w When) bool {
		switch w.Word {
		case now, next:
			return true
		case idle:
			return at.Idle
		}
		return slices.ContainsFunc(at.Events, func(e *event.Event) bool { return m.meets(w, e) })
	})
}

func (m *Message) meets(w When, e *event.Event) bool {
	if w.Word == stop {
		// 子 agent 停下是 actor.end。
		return sameActor(m.Actor, e.Actor) && (e.Type == event.TurnEnd || e.Type == event.ActorEnd)
	}
	// 条件里没写是谁时，只看收话的那个 agent 自己碰到的。
	return !e.Late && (w.Match.Actor != nil || sameActor(m.Actor, e.Actor)) && w.Match.Hits(e)
}

// Slot 是一次能送话的机会。
type Slot struct {
	Session string
	Actor   *string
	Way     Way
	Busy    bool // 它正在一轮里，看到附的话就会接着处理
}

// fits 看时候到了的一句话能不能走这条路。
func (m *Message) fits(s Slot) bool {
	if !sameActor(m.Actor, s.Actor) {
		return false
	}
	switch s.Way {
	case Text:
		// 会话没在干活时附话，它看不到，也不会动手。
		return !m.Urgent() && (m.Need == Read || s.Busy)
	case Continue:
		return !m.Urgent() && m.Need == Act
	case Wake:
		return m.Wake && !m.Again
	case Interrupt:
		return m.Urgent() && !m.Again
	}
	return false
}

func millis(at time.Time) int64 { return at.UnixMilli() }
