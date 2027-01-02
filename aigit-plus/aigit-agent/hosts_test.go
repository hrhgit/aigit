package main

import (
	"fmt"
	"slices"
	"strings"
	"testing"
	"time"
)

// 四家过同一套送话测试。
func onEveryHost(t *testing.T, test func(*testing.T, *rig)) {
	for _, name := range rigs {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			test(t, newRig(t, name))
		})
	}
}

func (r *rig) begin() {
	r.t.Helper()
	r.fire(onStart, "startup")
	r.fire(onPrompt, "做点事")
}

// 下一次能带话的时候就带上，写给宿主以后才算送到。
func TestNextAndFile(t *testing.T) {
	t.Parallel()
	onEveryHost(t, func(t *testing.T, r *rig) {
		r.begin()
		m := r.say("先看失败用例", "--when", "next", "--need", "read", "--from", "ci")
		if m.State != "waiting" {
			t.Errorf("刚收下应当是 waiting：%+v", m)
		}
		has(t, r.fire(onStep, ""), "[ci · "+m.ID+"] 先看失败用例")
		if got := r.becomes(m.ID, "delivered", ""); *got.Via != "text" {
			t.Errorf("应当是附话送的：%s", *got.Via)
		}
		if out := r.fire(onStep, ""); strings.Contains(out, "失败用例") {
			t.Errorf("说了两遍：%s", out)
		}
		file := r.say("api.rs 的返回值改了", "--when", `{"type":"tool.*","path":"api.rs"}`, "--need", "read")
		if out := r.fire(onWrite, "other.rs") + r.fire(onStep, ""); strings.Contains(out, "返回值") {
			t.Errorf("没碰到那个文件就说了：%s", out)
		}
		has(t, r.fire(onWrite, "api.rs")+r.fire(onStep, ""), "返回值改了")
		r.becomes(file.ID, "delivered", "")
	})
}

// 一轮要停下时：要它动手的让它接着做，看看就行的等到下一轮开始。
func TestTurnEnd(t *testing.T) {
	t.Parallel()
	onEveryHost(t, func(t *testing.T, r *rig) {
		r.begin()
		act := r.say("把文档也改了")
		read := r.say("顺便说一声", "--when", "turn.end", "--need", "read")
		if out := r.fire(onStep, ""); strings.Contains(out, "· ") {
			t.Errorf("还没停下就说了：%s", out)
		}
		out := r.fire(onStop, "")
		has(t, out, "把文档也改了")
		if strings.Contains(out, "顺便") {
			t.Errorf("不该为它接着做：%s", out)
		}
		if m := r.becomes(act.ID, "delivered", ""); *m.Via != "continue" {
			t.Errorf("应当是接着做：%s", *m.Via)
		}
		if out := r.fire(onStop, ""); strings.Contains(out, "· ") {
			t.Errorf("应当停下：%s", out)
		}
		has(t, r.fire(onPrompt, "继续"), "顺便说一声")
		r.becomes(read.ID, "delivered", "")
		if len(r.got()) != 0 {
			t.Errorf("不该叫醒它：%v", r.got())
		}
	})
}

// 闲着的会话被叫醒，开的那一轮不算用户说的。
func TestWake(t *testing.T) {
	t.Parallel()
	onEveryHost(t, func(t *testing.T, r *rig) {
		r.begin()
		r.fire(onStop, "")
		quiet := r.say("不急", "--when", "idle", "--need", "read")
		m := r.say("你派的卡做完了", "--from", "board")
		text := r.arrived(1)
		has(t, text, "[board · "+m.ID+"] 你派的卡做完了")
		if strings.Contains(text, "不急") {
			t.Errorf("看看就行的不该叫醒它：%s", text)
		}
		out := r.fire(onPrompt, text)
		has(t, out, "不急")
		if got := r.becomes(m.ID, "delivered", ""); *got.Via != "wake" {
			t.Errorf("应当是叫醒：%s", *got.Via)
		}
		r.becomes(quiet.ID, "delivered", "")
		last := slices.IndexFunc(r.events(), func(e seen) bool { return e.Type == "turn.start" && e.Data["by"] == "say" })
		if last < 0 {
			t.Errorf("新的一轮应当写明是底座开的：%+v", r.events())
		}
		if len(r.got()) != 1 {
			t.Errorf("叫了 %d 次", len(r.got()))
		}
	})
}

// 宿主没收下就接着等，能送了再送。
func TestRefusedThenTaken(t *testing.T) {
	t.Parallel()
	onEveryHost(t, func(t *testing.T, r *rig) {
		r.begin()
		r.fire(onStop, "")
		if r.host == "claude" {
			r.status("busy") // 它从不回话，只能从登记里看出来
		}
		r.set("refuse")
		m := r.say("醒醒")
		if got := r.becomes(m.ID, "waiting", "refused"); got.Detail == "" {
			t.Error("没写为什么没送成")
		}
		if st := r.scene.status(); len(st.Messages) != 1 || st.Messages[0].Reason != "refused" {
			t.Errorf("状态里应当写明叫不醒：%+v", st.Messages)
		}
		r.set("")
		r.status("idle")
		r.fire(onPrompt, r.arrived(1))
		r.becomes(m.ID, "delivered", "")
	})
}

// 没有回音：先查会话记录。找到了算送到，查不清的停在 unsure，不再发。
func TestNoAnswer(t *testing.T) {
	t.Parallel()
	onEveryHost(t, func(t *testing.T, r *rig) {
		r.begin()
		r.fire(onStop, "")
		r.set("silent")
		first := r.say("第一句")
		r.remember(r.line(r.arrived(1)))
		r.becomes(first.ID, "delivered", "")

		r.status("busy")
		r.status("idle")
		second := r.say("第二句")
		r.arrived(2)
		r.status("busy") // 它动了，但记录里没有这句话
		r.becomes(second.ID, "unsure", "")
		time.Sleep(500 * time.Millisecond)
		if n := len(r.got()); n != 2 {
			t.Errorf("一共该送 2 次，送了 %d 次", n)
		}
		// 后来真的到了，就改过来。
		r.fire(onPrompt, r.got()[1])
		r.becomes(second.ID, "delivered", "")
	})
}

// 停不下手上一轮的宿主当场说明，不悄悄改成排队。
func TestInterrupt(t *testing.T) {
	t.Parallel()
	onEveryHost(t, func(t *testing.T, r *rig) {
		r.begin()
		if r.host == "agy" || r.host == "dsh" {
			if code := r.refused("say", r.to, "停", "--when", "interrupt"); code != "unsupported" {
				t.Errorf("应当报 unsupported：%s", code)
			}
			m := r.say("停", "--when", `["interrupt","next"]`)
			has(t, r.fire(onStep, ""), "停")
			r.becomes(m.ID, "delivered", "")
			return
		}
		if r.host == "codex" {
			r.appServer()
		}
		m := r.say("停，换个方向", "--when", "interrupt")
		text := r.arrived(1)
		has(t, text, "停，换个方向")
		r.fire(onPrompt, text)
		if got := r.becomes(m.ID, "delivered", ""); *got.Via != "interrupt" {
			t.Errorf("应当是停下再说：%s", *got.Via)
		}
		if out := r.fire(onStep, ""); strings.Contains(out, "换个方向") {
			t.Errorf("说了两遍：%s", out)
		}
	})
}

// 连着让它接着做最多三次，再有就留着，等用户发话。
func TestNoEndlessPushing(t *testing.T) {
	t.Parallel()
	onEveryHost(t, func(t *testing.T, r *rig) {
		r.begin()
		for i := range 3 {
			r.say(fmt.Sprintf("第 %d 件", i))
			has(t, r.fire(onStop, ""), fmt.Sprintf("第 %d 件", i))
		}
		last := r.say("第四件")
		if out := r.fire(onStop, ""); strings.Contains(out, "第四件") {
			t.Errorf("该停了：%s", out)
		}
		r.becomes(last.ID, "waiting", "streak")
		if st := r.scene.status(); len(st.Messages) != 1 || st.Messages[0].Reason != "streak" {
			t.Errorf("状态里应当报出来：%+v", st.Messages)
		}
		if len(r.got()) != 0 {
			t.Errorf("也不该改成叫醒：%v", r.got())
		}
		has(t, r.fire(onPrompt, "好了继续"), "第四件")
		r.becomes(last.ID, "delivered", "")
	})
}
