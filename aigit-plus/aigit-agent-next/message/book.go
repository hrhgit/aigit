package message

import (
	"cmp"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"maps"
	"slices"
	"sync"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// keepOver 是送完或丢弃的话还留多久，供人查。
const keepOver = 7 * 24 * time.Hour

// Book 是全部的话。收下、开始送、送到、丢弃都先落盘再往下走。
type Book struct {
	table *store.Table
	tell  func(Message)

	mu   sync.Mutex
	all  map[string]*Message
	held map[string]bool // 挑中了正在问发送者，还没开始送的
}

// Open 打开记录。bad 是读不出来的行数。
func Open(path string) (b *Book, bad int, err error) {
	table, bad, err := store.OpenDurable(path)
	if err != nil {
		return nil, bad, err
	}
	all, err := decode(table.Rows())
	return &Book{table: table, tell: func(Message) {}, all: all, held: map[string]bool{}}, bad, err
}

// Peek 只读一遍，不改文件。
func Peek(path string) ([]Message, error) {
	rows, _, err := store.ReadTable(path)
	if err != nil {
		return nil, err
	}
	all, err := decode(rows)
	return list(all, func(*Message) bool { return true }), err
}

func decode(rows map[string]jsontext.Value) (map[string]*Message, error) {
	all := map[string]*Message{}
	for id, data := range rows {
		m := &Message{}
		if err := json.Unmarshal(data, m); err != nil {
			return nil, kit.Errorf("data", "消息 %s 读不出来：%v", id, err)
		}
		all[id] = m
	}
	return all, nil
}

// list 按收下的先后给出挑中的。
func list(all map[string]*Message, pick func(*Message) bool) []Message {
	found := []Message{}
	for _, m := range all {
		if pick(m) {
			found = append(found, *m)
		}
	}
	slices.SortFunc(found, func(a, b Message) int { return cmp.Or(cmp.Compare(a.At, b.At), cmp.Compare(a.ID, b.ID)) })
	return found
}

// Start 开始往外说每句话走到了哪一步。上次停下前没来得及说的先补上。
func (b *Book) Start(tell func(Message)) {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.tell = tell
	for _, m := range list(b.all, func(m *Message) bool { return m.Told < m.Steps }) {
		b.announce(b.all[m.ID])
	}
}

func (b *Book) announce(m *Message) {
	b.tell(*m)
	m.Told = m.Steps
	// 没记上的话重启后会再说一遍，事件那边按编号去重。
	_ = b.table.Put(m.ID, m)
}

// change 改几句话：先落盘，再换掉内存里的，再说出去。没存成就当没改。
func (b *Book) change(ids []string, edit func(*Message)) error {
	var fresh []*Message
	var rows []store.Row
	for _, id := range ids {
		m := *b.all[id]
		before := m.State
		edit(&m)
		if m.State != before {
			m.Steps, m.Since = m.Steps+1, millis(time.Now())
		}
		fresh, rows = append(fresh, &m), append(rows, store.Row{Key: id, Value: &m})
	}
	if len(rows) == 0 {
		return nil
	}
	if err := b.table.Save(rows...); err != nil {
		return err
	}
	for _, m := range fresh {
		b.all[m.ID] = m
		if m.Told < m.Steps {
			b.announce(m)
		}
	}
	return nil
}

func drop(reason string) func(*Message) {
	return func(m *Message) { m.State, m.Reason = Dropped, &reason }
}

// Accept 收下几句话，落盘以后才返回。同一次请求重发时给出上次的结果。
// 同一个发送者、同一个键、同一个收件人的，替换掉还没送出的旧话。
func (b *Book) Accept(fresh []*Message) ([]Message, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	if len(fresh) == 0 {
		return []Message{}, nil
	}
	same := func(m *Message) bool { return m.Request == fresh[0].Request }
	if old := list(b.all, same); len(old) > 0 {
		return old, nil
	}
	var old []string
	rows := []store.Row{}
	for _, m := range fresh {
		if m.Key != nil {
			for id, o := range b.all {
				if !o.State.Over() && o.Key != nil && *o.Key == *m.Key && o.From == m.From && o.To == m.To && sameActor(o.Actor, m.Actor) {
					old = append(old, id)
				}
			}
		}
		m.Since, m.Steps = m.At, 1
		rows = append(rows, store.Row{Key: m.ID, Value: m})
	}
	// 新的先落盘再丢旧的。中间断了顶多两句都在，不会两句都没有。
	if err := b.table.Save(rows...); err != nil {
		return nil, err
	}
	for _, m := range fresh {
		b.all[m.ID] = m
		b.announce(m)
	}
	if err := b.withdraw(old, Replaced); err != nil {
		return nil, err
	}
	return list(b.all, same), nil
}

// withdraw 不送了。正在送的收不回来，记下来，没送成时就丢掉。
func (b *Book) withdraw(ids []string, reason string) error {
	return b.change(ids, func(m *Message) {
		if m.State == Waiting && !b.held[m.ID] {
			drop(reason)(m)
		} else if !m.State.Over() {
			m.Gone = &reason
		}
	})
}

// Recall 撤回对得上的，给出它们现在的样子。已经送到的不变。
func (b *Book) Recall(pick func(Message) bool) ([]Message, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	ids := b.ids(func(m *Message) bool { return pick(*m) })
	err := b.withdraw(slices.DeleteFunc(slices.Clone(ids), func(id string) bool { return b.all[id].State.Over() }), Recalled)
	return list(b.all, func(m *Message) bool { return slices.Contains(ids, m.ID) }), err
}

func (b *Book) ids(pick func(*Message) bool) (ids []string) {
	for _, m := range list(b.all, pick) {
		ids = append(ids, m.ID)
	}
	return ids
}

// List 给出对得上的。
func (b *Book) List(pick func(Message) bool) []Message {
	b.mu.Lock()
	defer b.mu.Unlock()
	return list(b.all, func(m *Message) bool { return pick(*m) })
}

// Live 说这个会话还有没有没送完的。hook 每次都先问它，没有就什么都不用做。
func (b *Book) Live(session string) bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	for _, m := range b.all {
		if m.To == session && !m.State.Over() {
			return true
		}
	}
	return false
}

// Ripen 看刚发生的事让哪些话到了时候，顺带丢掉过期的。
func (b *Book) Ripen(session string, at Moment) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	if err := b.expire(func(m *Message) bool { return m.To == session }); err != nil {
		return err
	}
	return b.change(b.ids(func(m *Message) bool {
		return m.To == session && m.State == Waiting && !m.Ripe && m.ripens(at)
	}), func(m *Message) { m.Ripe = true })
}

func (b *Book) expire(pick func(*Message) bool) error {
	at := millis(time.Now())
	return b.withdraw(b.ids(func(m *Message) bool {
		return m.Until != nil && *m.Until <= at && m.Gone == nil && !m.State.Over() && pick(m)
	}), Expired)
}

// Take 挑出能走这条路的。挑中的别处拿不到，之后要么 Send，要么 Release。
func (b *Book) Take(s Slot) []Message {
	b.mu.Lock()
	defer b.mu.Unlock()
	at := millis(time.Now())
	got := list(b.all, func(m *Message) bool {
		return m.To == s.Session && m.State == Waiting && m.Ripe && !b.held[m.ID] && m.fits(s) && (m.Until == nil || *m.Until > at)
	})
	for _, m := range got {
		b.held[m.ID] = true
	}
	return got
}

// Release 放回挑中但这次不送的。
func (b *Book) Release(all []*Message) {
	b.mu.Lock()
	defer b.mu.Unlock()
	var gone []string
	for _, m := range all {
		delete(b.held, m.ID)
		if now := b.all[m.ID]; now.State == Waiting && now.Gone != nil {
			gone = append(gone, m.ID)
		}
	}
	_ = b.change(gone, func(m *Message) { drop(*m.Gone)(m) })
}

// Decline 是送之前发送者说不用了。
func (b *Book) Decline(m *Message, why string) {
	b.mu.Lock()
	defer b.mu.Unlock()
	delete(b.held, m.ID)
	_ = b.change([]string{m.ID}, func(m *Message) {
		drop(Declined)(m)
		m.Detail = why
	})
}

// Send 记下这几句马上要送，落盘以后才能真的送。已经被撤回的不送，给出还要送的。
func (b *Book) Send(all []*Message, way Way, try string) ([]*Message, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	kept := slices.DeleteFunc(slices.Clone(all), func(m *Message) bool { return b.all[m.ID].Gone != nil })
	text := map[string]string{}
	for _, m := range kept {
		text[m.ID] = m.Text
	}
	at := millis(time.Now())
	err := b.change(slices.Sorted(maps.Keys(text)), func(m *Message) {
		m.Text, m.State, m.Via, m.Try, m.Reason, m.Detail = text[m.ID], Sending, &way, &Try{try, at}, nil, ""
	})
	for _, m := range all {
		delete(b.held, m.ID)
		if now := b.all[m.ID]; now.Gone != nil && now.State == Waiting {
			_ = b.change([]string{m.ID}, func(m *Message) { drop(*m.Gone)(m) })
		}
	}
	return kept, err
}

// Tried 是这次 hook 已经开始送的。它断开重问时要照原样再给一遍。
func (b *Book) Tried(try string, way Way) []Message {
	return b.List(func(m Message) bool {
		return m.State == Sending && m.Try.ID == try && *m.Via == way
	})
}

// Confirm 是送到了。已经丢弃的也改过来，以实际发生的为准。
func (b *Book) Confirm(session string, ids []string) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.change(b.ids(func(m *Message) bool {
		return m.To == session && m.State != Delivered && slices.Contains(ids, m.ID)
	}), func(m *Message) { m.State, m.Reason, m.Detail = Delivered, nil, "" })
}

// Ack 是 hook 程序说写给宿主了没有。
func (b *Book) Ack(try string, ok bool) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.change(b.ids(func(m *Message) bool {
		return (m.State == Sending || m.State == Unsure) && m.Try.ID == try && !m.Via.Outside()
	}), func(m *Message) {
		if ok {
			m.State = Delivered
		} else {
			back(m, Refused, "没能写给宿主")
		}
	})
}

// back 退回去接着等。等的时候已经到了，一有机会就再送。
func back(m *Message, reason, detail string) {
	if m.Gone != nil {
		drop(*m.Gone)(m)
		return
	}
	m.State, m.Reason, m.Detail = Waiting, &reason, detail
}

// Refuse 是宿主明确没收下，或记录证明没送到。
func (b *Book) Refuse(ids []string, detail string) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.change(b.open(ids), func(m *Message) {
		if *m.Via != Interrupt {
			back(m, Refused, detail)
			return
		}
		// 没能停下手上的一轮。写了别的时机的接着等，没写的不悄悄改成排队。
		m.When = slices.DeleteFunc(slices.Clone(m.When), func(w When) bool { return w.Word == now })
		if len(m.When) == 0 {
			drop(NoInterrupt)(m)
			m.Detail = detail
			return
		}
		back(m, NoInterrupt, detail)
		m.Ripe = false
	})
}

// open 只留还没定下来的，等回音的时候可能已经确认了。
func (b *Book) open(ids []string) []string {
	return b.ids(func(m *Message) bool {
		return slices.Contains(ids, m.ID) && (m.State == Sending || m.State == Unsure)
	})
}

// Doubt 是送出去没有回音。
func (b *Book) Doubt(ids []string, detail string) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.change(b.open(ids), func(m *Message) { m.State, m.Detail = Unsure, detail })
}

// Calm 是会话闲着、又不许叫醒它时，把要停下来说的改成下一轮开始时说。
func (b *Book) Calm(session string) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.change(b.ids(func(m *Message) bool {
		return m.To == session && m.State == Waiting && !m.Wake && m.wants(now)
	}), func(m *Message) {
		m.When = append(slices.DeleteFunc(slices.Clone(m.When), func(w When) bool { return w.Word == now }), word(next))
	})
}

// Note 写明一句话为什么还没送，只给人看，不算走了一步。
func (b *Book) Note(ids []string, reason, detail string) {
	b.mu.Lock()
	defer b.mu.Unlock()
	_ = b.change(b.ids(func(m *Message) bool {
		return slices.Contains(ids, m.ID) && m.State == Waiting && (m.Reason == nil || *m.Reason != reason || m.Detail != detail)
	}), func(m *Message) { m.Reason, m.Detail = &reason, detail })
}

// End 是会话或子 agent 结束了，还没送的丢掉。写了 revive 的留着，等会话再来。
func (b *Book) End(session string, gone func(Message) bool) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.withdraw(b.ids(func(m *Message) bool {
		return m.To == session && !m.State.Over() && m.Gone == nil && !m.Revive && gone(*m)
	}), Ended)
}

// Tidy 丢掉过期的，忘掉早就送完的。
func (b *Book) Tidy() error {
	b.mu.Lock()
	defer b.mu.Unlock()
	if err := b.expire(func(*Message) bool { return true }); err != nil {
		return err
	}
	old := millis(time.Now().Add(-keepOver))
	for _, id := range b.ids(func(m *Message) bool { return m.State.Over() && m.Since < old }) {
		if err := b.table.Put(id, nil); err != nil {
			return err
		}
		delete(b.all, id)
	}
	return nil
}

// Close 关掉文件。
func (b *Book) Close() { b.table.Close() }
