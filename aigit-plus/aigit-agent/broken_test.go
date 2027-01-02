package main

import (
	"strings"
	"testing"
)

// 每一步的前后杀掉底座，话都恰好说一遍。
func TestKilledAtEveryStep(t *testing.T) {
	t.Parallel()
	onEveryHost(t, func(t *testing.T, r *rig) {
		r.begin()
		heard := ""
		once := func(where string, m said, state string) {
			t.Helper()
			if got := r.becomes(m.ID, state, ""); got.Text != m.Text {
				t.Errorf("%s：内容变了", where)
			}
			times := strings.Count(heard+strings.Join(r.got(), ""), m.ID)
			if want := map[string]int{"delivered": 1, "unsure": 0}[state]; times != want {
				t.Errorf("%s：应当说 %d 遍，说了 %d 遍", where, want, times)
			}
		}
		for _, where := range []string{"say.before", "say.saved"} {
			r.dieAt(where)
			m := r.say("收下时 "+where, "--when", "next")
			r.died()
			heard += r.fire(onStep, "") + r.fire(onStep, "")
			once(where, m, "delivered")
		}
		for _, where := range []string{"hook.before", "hook.sending", "hook.answered", "ack.before", "ack.saved"} {
			m := r.say("附话时 "+where, "--when", "next")
			r.dieAt(where)
			heard += r.fire(onStep, "")
			r.died()
			heard += r.fire(onStep, "")
			once(where, m, "delivered")
		}
		for _, where := range []string{"hook.before", "hook.sending", "hook.answered"} {
			m := r.say("停下时 " + where)
			r.dieAt(where)
			out := r.fire(onStop, "")
			r.died()
			has(t, out, m.ID)
			heard += out
			once(where, m, "delivered")
		}
		r.fire(onPrompt, "接着来")
		r.fire(onStop, "")
		for n, where := range []string{"wake.before", "wake.called", "wake.saved", "wake.sending"} {
			r.dieAt(where)
			m := r.say("叫醒时 " + where)
			r.died()
			if where == "wake.sending" && r.host != "claude" {
				// 没送出去，可是这几家证明不了，只能说查不清，不敢再发。
				once(where, m, "unsure")
				return
			}
			r.scene.status() // 有人来问，底座才会再起来
			r.message(m.ID)
			r.fire(onPrompt, r.arrived(n+1))
			once(where, m, "delivered")
			r.fire(onPrompt, "又来了") // 用户说过话，次数重新数
			r.fire(onStop, "")
		}
	})
}

// hook 程序写完以后没能告诉底座，留下的文件等它起来再读。
func TestAckLeftInAFile(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	m := r.say("写到了", "--when", "next")
	r.dieAt("ack.before")
	has(t, r.fire(onStep, ""), m.ID)
	r.died()
	r.becomes(m.ID, "delivered", "")
}
