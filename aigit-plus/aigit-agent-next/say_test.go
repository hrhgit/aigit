package main

import (
	"encoding/json/v2"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
)

// 会话和参数不对时当场说明。
func TestSayRefuses(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	for code, args := range map[string][]string{
		"no_session": {"claude/nobody", "在吗"},
		"no_actor":   {r.to, "在吗", "--actor", "a9"},
		"usage":      {r.to, "看看", "--need", "read"},
		"when":       {r.to, "看看", "--when", "tomorrow"},
	} {
		if got := r.refused(append([]string{"say"}, args...)...); got != code && !(code == "when" && got == "usage") {
			t.Errorf("%v 应当报 %s：%s", args, code, got)
		}
	}
	for _, args := range [][]string{
		{r.to, "给子 agent", "--actor", "a1", "--wake"}, {r.to, "给子 agent", "--actor", "a1", "--when", "interrupt"},
		{r.to, "问谁", "--check", "--from", "nobody"}, {r.to, "x", "--until", "明天"}, {r.to, " "}, {r.to, "x", "--need", "maybe"},
	} {
		if got := r.refused(append([]string{"say"}, args...)...); got != "usage" {
			t.Errorf("%v 应当报 usage：%s", args, got)
		}
	}
	r.fire(onEnd, "")
	if got := r.refused("say", r.to, "还在吗", "--revive=false"); got != "session_ended" {
		t.Errorf("应当报 session_ended：%s", got)
	}
}

// 替换、撤回、过期、自己引起的，都不说，写明原因。
func TestDropped(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	old := r.say("旧的进度", "--from", "board", "--key", "card:7", "--when", "next")
	other := r.say("别家同名的", "--from", "ci", "--key", "card:7", "--when", "next")
	fresh := r.say("新的进度", "--from", "board", "--key", "card:7", "--when", "next")
	r.becomes(old.ID, "dropped", "replaced")
	byKey := r.say("要撤回", "--from", "board", "--key", "k", "--when", "next")
	byID := r.say("也要撤回", "--when", "next")
	r.ask(&struct{}{}, "recall", "--from", "board", "--key", "k")
	r.ask(&struct{}{}, "recall", byID.ID)
	r.becomes(byKey.ID, "dropped", "recalled")
	r.becomes(byID.ID, "dropped", "recalled")
	late := r.say("过期了", "--when", "next", "--until", "1ms")
	self := r.say("你停了自己的卡", "--when", "next", "--cause", r.to)
	events := r.events()
	mine := r.say("你改了自己的文件", "--when", "next", "--cause", events[0].ID)
	r.becomes(self.ID, "dropped", "self")
	r.becomes(mine.ID, "dropped", "self")
	out := r.fire(onStep, "")
	r.becomes(late.ID, "dropped", "expired")
	has(t, out, "新的进度", "别家同名的")
	for _, no := range []string{"旧的", "撤回", "过期", "自己"} {
		if strings.Contains(out, no) {
			t.Errorf("不该说 %s：%s", no, out)
		}
	}
	r.becomes(fresh.ID, "delivered", "")
	r.becomes(other.ID, "delivered", "")
	// 送到以后再撤回，如实说已经送到。
	r.ask(&struct{}{}, "recall", fresh.ID)
	r.becomes(fresh.ID, "delivered", "")
}

// 用户问起一条话，引用它的编号，不能替还没有送出的那条话签收。
func TestQuotedMarkIsNotAReceipt(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	say := func(text string) said {
		return r.say(text, "--from", "ci", "--when", `{"type":"tool.*","path":"api.rs"}`, "--need", "read")
	}
	waiting := say("核对返回值")
	recalled := say("已经撤回")
	r.ask(&struct{}{}, "recall", recalled.ID)
	r.fire(onPrompt, "查一下 [ci · "+waiting.ID+"] 和 [ci · "+recalled.ID+"] 的状态")
	if got := r.message(waiting.ID); got.State != "waiting" {
		t.Errorf("还没到发送的时候：%+v", got)
	}
	if got := r.message(recalled.ID); got.State != "dropped" {
		t.Errorf("已经撤回：%+v", got)
	}
	has(t, r.fire(onWrite, "api.rs")+r.fire(onStep, ""), waiting.ID)
	r.becomes(waiting.ID, "delivered", "")
}

// 每次变化都有事件，里面没有正文。
func TestMessageEvents(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.plugin("board", `{"v":1,"match":{"type":"message.*"}}`)
	r.begin()
	m := r.say("正文在这", "--from", "board", "--when", "next", "--key", "k")
	r.fire(onStep, "")
	dropped := r.say("不要了", "--when", "next")
	r.ask(&struct{}{}, "recall", dropped.ID)
	var got []string
	r.eventually("发送者没收到全部变化", func() bool {
		got = nil
		for _, e := range r.scene.got("board") {
			got = append(got, fmt.Sprint(e["type"]))
		}
		return len(got) == 4
	})
	if s := strings.Join(got, " "); s != "message.sent message.delivered message.sent message.dropped" {
		t.Errorf("变化不对：%s", s)
	}
	first := r.scene.got("board")[0]
	data, _ := first["data"].(map[string]any)
	if data["message"] != m.ID || data["from"] != "board" || data["key"] != "k" || strings.Contains(fmt.Sprint(first), "正文") {
		t.Errorf("事件内容不对：%v", first)
	}
}

// 一轮停下时几家的话合成一条，要动手的在前，一家的话挨在一起。太长的留头尾。
func TestMergedAndShortened(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	r.say("甲一", "--from", "aa", "--when", "next", "--need", "read")
	r.say("乙一", "--from", "bb", "--when", "next")
	r.say("甲二", "--from", "aa", "--when", "next", "--need", "read")
	long := r.say("头"+strings.Repeat("长", 3000)+"尾", "--from", "cc", "--when", "next", "--need", "read")
	out := r.fire(onStep, "")
	at := -1
	for _, part := range []string{"乙一", "甲一", "甲二", "头", "尾"} {
		next := strings.Index(out, part)
		if next <= at {
			t.Errorf("%s 的先后不对：%s", part, out)
		}
		at = next
	}
	has(t, out, "aigit agent messages "+long.ID)
	if n := len([]rune(out)); n > 1400 {
		t.Errorf("一家的附注太长：%d 字", n)
	}
	if got := r.message(long.ID); len([]rune(got.Text)) != 3002 {
		t.Error("应当查得到全文")
	}
	// 一次放不下的留到下一次。
	var ids []string
	for i := range 3 {
		ids = append(ids, r.say(strings.Repeat(fmt.Sprint(i), 6000), "--when", "next").ID)
	}
	all := r.fire(onStep, "")
	if n := len([]rune(all)); n > 10400 {
		t.Errorf("一次说了 %d 字", n)
	}
	all += r.fire(onStep, "")
	for _, id := range ids {
		if strings.Count(all, "· "+id) != 1 {
			t.Errorf("%s 应当恰好说一遍", id)
		}
	}
}

// 送之前问发送者：照送、换内容、不送，问不到就照送并写明。
func TestCheckedBeforeSending(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.plugin("ci", `{"v":1,"match":{"type":"session.end"}}`)
	r.begin()
	for _, c := range []struct{ do, want, state string }{
		{`say {"keep":true}`, "主干坏了", "delivered"},
		{"", "主干坏了", "delivered"},
		{`say {"text":"主干又坏了，这次是别处"}`, "这次是别处", "delivered"},
		{`say {"drop":"已经修好"}`, "", "dropped"},
		{"crash 出错", "（发送时没能核对）", "delivered"},
		{"sleep 4000", "（发送时没能核对）", "delivered"},
	} {
		r.do("ci", c.do)
		m := r.say("主干坏了", "--from", "ci", "--check", "--when", "next")
		out := r.fire(onStep, "")
		if c.want == "" && strings.Contains(out, "主干") || !strings.Contains(out, c.want) {
			t.Errorf("%s 之后说的是 %s", c.do, out)
		}
		r.becomes(m.ID, c.state, "")
	}
	first := r.scene.got("ci")[0]
	if data, _ := first["data"].(map[string]any); first["type"] != "message.check" || data["text"] != "主干坏了" {
		t.Errorf("问的内容不对：%v", first)
	}
}

// 子 agent 的话在它自己停下时说，不说给主 agent。它结束了，没办的交给会话，只是看看的丢掉。
func TestSayToActor(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	sub := func(event string) string {
		return r.hook(payload{"hook_event_name": event, "agent_id": "a1", "agent_type": "Explore", "prompt_id": "p1"}, r.env...)
	}
	sub("SubagentStart")
	m := r.say("多看一个目录", "--actor", "a1")
	never := `{"type":"tool.*","path":"never"}`
	late := r.say("换个人办", "--actor", "a1", "--when", never)
	look := r.say("看一眼", "--actor", "a1", "--when", never, "--need", "read")
	if out := r.fire(onStep, ""); strings.Contains(out, "多看") {
		t.Errorf("说给了主 agent：%s", out)
	}
	has(t, sub("SubagentStop"), "多看一个目录")
	r.becomes(m.ID, "delivered", "")
	if out := sub("SubagentStop"); out != "" {
		t.Errorf("应当停下：%s", out)
	}
	r.becomes(look.ID, "dropped", "ended")
	r.eventually("没有交给会话", func() bool { return strings.Contains(r.message(late.ID).Text, "a1") })
	has(t, r.fire(onStop, ""), "换个人办", "原本要子 agent a1 办")
	r.becomes(late.ID, "delivered", "")
}

// 会话结束时没送的留到它回来，结束以后才来的也留。写明不留的丢掉。
func TestEndedAndRevived(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	gone := r.say("来不及了", "--when", `{"type":"tool.*","path":"never"}`, "--revive=false")
	kept := r.say("等你回来", "--when", "next")
	r.fire(onEnd, "")
	r.becomes(gone.ID, "dropped", "ended")
	after := r.say("你派的卡做完了", "--when", "next", "--need", "read")
	if m := r.message(kept.ID); m.State != "waiting" {
		t.Errorf("应当留着：%+v", m)
	}
	// 看看就行的一回来就说，要动手的等它开工。
	out := r.fire(onStart, "resume") + r.fire(onPrompt, "继续")
	for _, want := range []string{"等你回来", "你派的卡做完了"} {
		if strings.Count(out, want) != 1 {
			t.Errorf("%s 应当说一遍：%s", want, out)
		}
	}
	r.becomes(kept.ID, "delivered", "")
	r.becomes(after.ID, "delivered", "")
}

// 按条件挑会话，当场挑定，之后来的不算。
func TestPickByCondition(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	count := func(to string) int {
		var got struct{ Messages []said }
		r.ask(&got, "say", to, "大家好", "--when", "next", "--need", "read")
		return len(got.Messages)
	}
	if n := count(`{"state":"idle"}`); n != 0 {
		t.Errorf("没有闲着的，挑了 %d 个", n)
	}
	if n := count(fmt.Sprintf(`{"dir":%q,"state":"busy"}`, r.dir)); n != 1 {
		t.Errorf("应当挑中 1 个，挑了 %d 个", n)
	}
	if out := r.hook(payload{"session_id": "s2", "hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_use_id": "z", "tool_input": map[string]any{"command": "ls"}, "tool_response": "x"}); strings.Contains(out, "大家好") {
		t.Errorf("后来的会话不该收到：%s", out)
	}
	has(t, r.fire(onStep, ""), "大家好")
}

// 插件不经命令行，直接连上也能说，同一个编号重发不会多说。
func TestSayOverTheSocket(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	for range 2 {
		c, err := net.Dial("unix", r.home.Socket())
		if err != nil {
			t.Fatal(err)
		}
		conn := wire.Wrap(c)
		args := fmt.Sprintf(`{"to":%q,"text":"直接说","when":"next","from":"ci"}`, r.to)
		if err := conn.Send(wire.Request{V: wire.Version, Op: "say", ID: "same", Cwd: r.dir, Args: []byte(args)}, nil); err != nil {
			t.Fatal(err)
		}
		var reply wire.Reply
		if err := conn.Receive(&reply); err != nil || !reply.OK {
			t.Fatalf("%v %+v", err, reply)
		}
		_ = conn.Close()
	}
	if out := r.fire(onStep, ""); strings.Count(out, "直接说") != 1 {
		t.Errorf("应当说一遍：%s", out)
	}
}

// 被人中断的会话，用户再发话之前不叫醒它。
func TestHaltedIsLeftAlone(t *testing.T) {
	t.Parallel()
	r := newRig(t, "codex")
	r.begin()
	m := r.say("还有一件事")
	p := r.raw(onStop, "")
	p["hook_event_name"] = "Interrupt"
	raw := r.raw
	r.raw = func(string, string) payload { return p }
	r.fire(onStop, "")
	r.raw = raw
	r.becomes(m.ID, "waiting", "halted")
	if len(r.got()) != 0 {
		t.Errorf("不该叫醒：%v", r.got())
	}
	has(t, r.fire(onPrompt, "继续吧"), "还有一件事")
}

// 下面四条重放旧底座的毛病。

// 闲着时自动压缩上下文会补发一次会话开始，仍算闲着。2027-01-01-claude-idle-lost-after-idle-compaction
func TestStillIdleAfterCompaction(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	r.fire(onStop, "")
	if out := r.fire(onStart, "compact"); out != "" {
		t.Errorf("没话可说：%s", out)
	}
	r.say("醒醒")
	has(t, r.arrived(1), "醒醒")
}

// 子 agent 在主会话停下后才结束，主会话仍算闲着。2026-12-29-claude-idle-lost-after-subagent-stop
func TestStillIdleAfterSubagentStops(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	sub := func(p payload) {
		p["agent_id"], p["agent_type"], p["prompt_id"] = "a1", "Explore", "p1"
		r.hook(p, r.env...)
	}
	sub(payload{"hook_event_name": "SubagentStart"})
	r.fire(onStop, "")
	sub(pre("sub1", "ls"))
	sub(payload{"hook_event_name": "SubagentStop"})
	r.say("醒醒")
	has(t, r.arrived(1), "醒醒")
}

// 主会话停下、后台命令还在跑，照样叫醒。2026-12-29-todo-held-while-background-runs
func TestWokenWhileBackgroundRuns(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	p := r.raw(onStop, "")
	p["background_tasks"] = []payload{{"id": "b1", "type": "shell", "status": "running"}}
	r.hook(p, r.env...)
	r.scene.status()
	r.status("idle")
	r.say("醒醒")
	has(t, r.arrived(1), "醒醒")
}

// 会话换了目录、换了仓库，甚至到了没接入的仓库，话都跟着它。2026-12-30-todo-stuck-in-other-dir
func TestFollowsTheSessionAcrossDirectories(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	first := r.dir
	for _, place := range []struct {
		name    string
		managed bool
	}{{"other", true}, {"plain", false}} {
		r.dir = first
		m := r.say("跟着你走", "--when", "next")
		r.dir = filepath.Join(r.base, place.name)
		r.git("init", "-q", r.dir)
		if place.managed {
			if err := os.Mkdir(filepath.Join(r.dir, ".git", "aigit"), 0o700); err != nil {
				t.Fatal(err)
			}
		}
		has(t, r.fire(onStep, ""), m.ID)
		r.becomes(m.ID, "delivered", "")
	}
	r.fire(onStop, "")
	r.dir = first
	r.say("醒醒")
	has(t, r.arrived(1), "醒醒")
}

// hook 程序拿到回答就被宿主杀了，没来得及确认：到时候去会话记录里查，证明没送到就再送。
// 查不清的，等会话又有动静再说一遍，写明可能送到过。
func TestUnconfirmedHookAnswer(t *testing.T) {
	if testing.Short() {
		t.Skip("要等十几秒")
	}
	t.Parallel()
	for _, known := range []bool{true, false} {
		t.Run(fmt.Sprint(known), func(t *testing.T) {
			t.Parallel()
			unconfirmed(t, known)
		})
	}
}

func unconfirmed(t *testing.T, known bool) {
	r := newRig(t, "claude")
	r.begin()
	m := r.say("没说出去", "--when", "next")
	raw, err := json.Marshal(r.raw(onStep, ""))
	if err != nil {
		t.Fatal(err)
	}
	c, err := r.home.Dial(time.Second)
	if err != nil {
		t.Fatal(err)
	}
	hook := wire.NewHook("claude")
	reply, why := r.home.Ask(c, wire.Request{V: wire.Version, Op: "hook", ID: "killed", Cwd: r.dir, Size: len(raw)}, *hook, raw)
	if why != "" || !strings.Contains(string(reply.Data), m.ID) || r.message(m.ID).State != "sending" {
		t.Fatalf("应当正在送：%s %s", why, reply.Data)
	}
	want := "unsure"
	if known {
		want = "waiting"
		r.remember(payload{"type": "api-request", "timestamp": time.Now().Add(time.Second).UTC().Format(time.RFC3339Nano)})
	}
	reaches := func(state string) {
		t.Helper()
		for until := time.Now().Add(30 * time.Second); r.message(m.ID).State != state; time.Sleep(200 * time.Millisecond) {
			if time.Now().After(until) {
				t.Fatalf("没有走到 %s：%+v", state, r.message(m.ID))
			}
		}
	}
	reaches(want)
	if !known {
		if out := r.fire(onStep, ""); strings.Contains(out, "没说出去") {
			t.Errorf("还没再查就说了：%s", out)
		}
		reaches("waiting")
	}
	out := r.fire(onStep, "")
	has(t, out, "没说出去")
	if strings.Contains(out, "可能已经送到过") == known {
		t.Errorf("说法不对：%s", out)
	}
	r.becomes(m.ID, "delivered", "")
}
