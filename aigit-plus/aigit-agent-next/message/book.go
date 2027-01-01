package message

import (
	"cmp"
	"encoding/json/jsontext"
	"encoding/json/v2"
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

// 在副本上准备改动，这样可以和新收下的话一起存。
func (b *Book) edited(ids []string, edit func(*Message)) []*Message {
	fresh := make([]*Message, 0, len(ids))
	for _, id := range ids {
		m := *b.all[id]
		before := m.State
		edit(&m)
		if m.State != before {
			m.Steps, m.Since = m.Steps+1, millis(time.Now())
		}
		fresh = append(fresh, &m)
	}
	return fresh
}

func (b *Book) change(ids []string, edit func(*Message)) error {
	return b.save(b.edited(ids, edit))
}

// 先整批落盘，换掉内存里的，再说出去。事件中断后 Start 会补发。
func (b *Book) save(fresh []*Message) error {
	rows := make([]store.Row, len(fresh))
	for i, m := range fresh {
		rows[i] = store.Row{Key: m.ID, Value: m}
	}
	if err := b.table.Save(rows...); err != nil {
		return err
	}
	for _, m := range fresh {
		b.all[m.ID] = m
	}
	for _, m := range fresh {
		if m.Told < m.Steps {
			b.announce(m)
		}
	}
	return nil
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
	for _, m := range fresh {
		if m.Key != nil {
			for id, o := range b.all {
				if !o.State.Over() && o.Key != nil && *o.Key == *m.Key && o.From == m.From && o.To == m.To && sameActor(o.Actor, m.Actor) {
					old = append(old, id)
				}
			}
		}
		m.Since, m.Steps = m.At, 1
	}
	// 重试只查请求号，因此只要能读到新话，旧话就必须已经被替换。
	if err := b.save(slices.Concat(fresh, b.withdrawn(old, Replaced))); err != nil {
		return nil, err
	}
	return list(b.all, same), nil
}

// 选中但还在核对的话可以直接撤回。已开始送的要等回音，没送成就丢掉。
func (b *Book) withdrawn(ids []string, reason string) []*Message {
	return b.edited(ids, func(m *Message) {
		if m.State == Waiting {
			m.Drop(reason)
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
	active := slices.DeleteFunc(slices.Clone(ids), func(id string) bool { return b.all[id].State.Over() })
	err := b.save(b.withdrawn(active, Recalled))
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
	ids := b.ids(func(m *Message) bool {
		return m.Until != nil && *m.Until <= at && m.Gone == nil && !m.State.Over() && pick(m)
	})
	return b.save(b.withdrawn(ids, Expired))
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
	for _, m := range all {
		delete(b.held, m.ID)
	}
}

// Decline 是送之前发送者说不用了。
func (b *Book) Decline(m *Message, why string) {
	b.mu.Lock()
	defer b.mu.Unlock()
	delete(b.held, m.ID)
	if b.all[m.ID].State != Waiting {
		return
	}
	_ = b.change([]string{m.ID}, func(m *Message) {
		m.Drop(Declined)
		m.Detail = why
	})
}

// Send 记下这几句马上要送，落盘以后才能真的送。已经被撤回的不送，给出还要送的。
func (b *Book) Send(all []*Message, way Way, try string) ([]*Message, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	var ids []string
	checked := make(map[string]*Message, len(all))
	for _, m := range all {
		delete(b.held, m.ID)
		if b.all[m.ID].State == Waiting {
			ids = append(ids, m.ID)
			checked[m.ID] = m
		}
	}
	var kept []*Message
	at := millis(time.Now())
	err := b.change(ids, func(m *Message) {
		// 询问发送者期间可能已经到了截止时间。
		if m.Gone != nil {
			m.Drop(*m.Gone)
		} else if m.Until != nil && *m.Until <= at {
			m.Drop(Expired)
		} else {
			kept = append(kept, checked[m.ID])
			m.Text, m.State, m.Via, m.Try, m.Reason, m.Detail = checked[m.ID].Text, Sending, &way, &Try{try, at}, nil, ""
		}
	})
	return kept, err
}

// Tried 是这次 hook 已经开始送的。断开后拿同一编号重问，即使期间
// 已经记成查不清，也只能重取原话，否则新话的回执会连旧话一起签收。
func (b *Book) Tried(try string, way Way) []Message {
	return b.List(func(m Message) bool {
		return (m.State == Sending || m.State == Unsure) && m.Try.ID == try && *m.Via == way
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
		// 正要再说一遍时才来的回音也算数。
		open := m.State == Sending || m.State == Unsure || ok && m.Again && m.State == Waiting
		return open && m.Try.ID == try && !m.Via.Outside()
	}), func(m *Message) {
		if ok {
			m.State, m.Reason, m.Detail = Delivered, nil, ""
		} else {
			back(m, Refused, "没能写给宿主")
		}
	})
}

// back 退回去接着等。等的时候已经到了，一有机会就再送。
func back(m *Message, reason, detail string) {
	if m.Gone != nil {
		m.Drop(*m.Gone)
		return
	}
	m.State, m.Reason, m.Detail = Waiting, &reason, detail
}

// Refuse 是宿主明确没收下，或记录证明没送到。
func (b *Book) Refuse(try string, ids []string, detail string) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.change(b.open(try, ids), func(m *Message) {
		if *m.Via != Interrupt {
			back(m, Refused, detail)
			return
		}
		// 没能停下手上的一轮。写了别的时机的接着等，没写的不悄悄改成排队。
		if !m.Patient() {
			m.Drop(NoInterrupt)
			m.Detail = detail
			return
		}
		back(m, NoInterrupt, detail)
		m.Ripe = false
	})
}

// 查记录时不占锁，等查完可能已经另送了一次。只能退回或标疑原来那次。
func (b *Book) open(try string, ids []string) []string {
	return b.ids(func(m *Message) bool {
		return (m.State == Sending || m.State == Unsure) && m.Try.ID == try && slices.Contains(ids, m.ID)
	})
}

// Doubt 是送出去没有回音。
func (b *Book) Doubt(try string, ids []string, detail string) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.change(b.open(try, ids), func(m *Message) { m.State, m.Detail = Unsure, detail })
}

// Retry 把查不清的退回去，等它下次能带话时再说一遍。只随 hook 送，那条路
// 有回音，也不会为了同一句话一遍遍叫醒它。
func (b *Book) Retry(try string, ids []string) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.change(b.open(try, ids), func(m *Message) {
		back(m, Unheard, "送出过一次，没有回音")
		m.Again = true
		m.settle()
	})
}

// Interrupted 在重启时一次处理上次从外面送到一半的消息。
func (b *Book) Interrupted() error {
	b.mu.Lock()
	defer b.mu.Unlock()
	lost := b.ids(func(m *Message) bool { return m.State == Sending && m.Via.Outside() })
	return b.change(lost, func(m *Message) { m.State, m.Detail = Unsure, "送的时候底座停了" })
}

// Calm 是会话闲着、又不许叫醒它时，把要停下来说的改成下一轮开始时说。
func (b *Book) Calm(session string) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.change(b.ids(func(m *Message) bool {
		return m.To == session && m.State == Waiting && !m.Wake && m.Urgent()
	}), func(m *Message) {
		m.Patient()
		m.When = append(m.When, word(next))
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

// End 是会话或子 agent 结束了。给会话的留着等它回来，写明不留的才丢。
// 要子 agent 办、还没说的交给会话，只给子 agent 看看的随它去。
func (b *Book) End(session string, gone func(Message) bool) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	pass := func(m *Message) bool { return m.Actor != nil && m.Revive && m.Need == Act }
	left := func(keep bool) []string {
		return b.ids(func(m *Message) bool {
			return m.To == session && !m.State.Over() && m.Gone == nil && gone(*m) && pass(m) == keep &&
				(keep && m.State == Waiting || !keep && (m.Actor != nil || !m.Revive))
		})
	}
	up := b.edited(left(true), func(m *Message) {
		m.Text = "（原本要子 agent " + *m.Actor + " 办，它已经结束）" + m.Text
		m.Actor, m.When, m.Wake = nil, Usual(false), true
	})
	return b.save(slices.Concat(up, b.withdrawn(left(false), Ended)))
}

// Tidy 丢掉过期的，忘掉早就送完的。没说成的一直留着。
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
