package main

import (
	"cmp"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 改动没进主干时怎么办。会自己好的不说，只定时再核对。会话能处理的等它停下，
// 几个原因合成一条说一次。会话处理不了的报警给人看。三条之外没有第四种，
// 所以不会既不说也不报警。

// unlanded 记着说过什么、报着什么警、什么时候再核对。
type unlanded struct {
	Told   []string `json:"told"` // 已经告诉会话的原因
	Says   int      `json:"says"` // 说过几次，用来编话的编号
	Alarm  *alarm   `json:"alarm"`
	Retry  *retry   `json:"retry"`
	Timers int      `json:"timers"`
}

type alarm struct {
	Kind  string `json:"kind"`
	Text  string `json:"text"`
	Since int64  `json:"since"`
}

type retry struct {
	Since int64  `json:"since"` // 从什么时候起一直没好，Unix 秒
	Tries int    `json:"tries"`
	Timer string `json:"timer"`
	Due   int64  `json:"due"` // Unix 毫秒
}

// remedy 是一个原因该由谁解决。
type remedy int

const (
	byPerson  remedy = iota // 不认识的一律给人看
	bySession               // 告诉会话
	itself                  // 会自己好
	byCenter                // 排着队，等得太久时中心自己会报警
)

// trouble 是没能落地的一个原因。Kind 相同就是说过的那个。
type trouble struct {
	Kind string
	By   remedy
	Text string
}

// 内核和命令行的错误码各归谁。不在这里的都要人看。
var remedies = map[string]remedy{
	"unresolved": bySession, "merging": bySession, "unfinished_write": bySession, "unsettled": bySession, "blocked": bySession, "git_busy": bySession,
	"path": bySession, "submodule": bySession, "odd_head": bySession, "stale_follow": bySession, "unrelated": bySession, "behind": bySession,
	"busy": itself, "changed": itself, "moved": itself, "following": itself, "nested": itself, "closed": itself, "replaced": itself, "main_moved": itself,
}

func recordFailed(err *kit.Error) trouble {
	t := trouble{Kind: "record/" + err.Code, By: remedies[err.Code], Text: "没能记下这次改动：" + quoted(err.Message)}
	switch {
	case t.By != bySession:
	case err.Code == "behind":
		t.Text += "。运行 aigit sync 接上。"
	default:
		t.Text += "。处理好以后照常结束这一轮，就会重新记下。"
	}
	return t
}

func centerFailed(err error) trouble {
	e := kit.AsError(err)
	t := trouble{Kind: "center/" + e.Code, By: remedies[e.Code], Text: "中心没能排上这一版：" + quoted(e.Message)}
	if t.By == bySession {
		t.Text += "。处理好以后照常结束这一轮，就会重新落。"
	}
	return t
}

// checksFailed 是会话自己跑的检查没过，所以没有申请落地。提交过或已经申请过的不算。
func (w *work) checksFailed() []trouble {
	if w.Commit || len(w.Failed) == 0 || w.Asked != "" && w.Asked == w.Version {
		return nil
	}
	var problems []trouble
	for _, failed := range []bool{true, false} {
		if issue := w.checkProblem(failed); issue != nil {
			problems = append(problems, *issue)
		}
	}
	return problems
}

func (w *work) checkProblem(failed bool) *trouble {
	var scopes, names []string
	for scope, definite := range w.Failed {
		if definite != failed {
			continue
		}
		scopes = append(scopes, scope)
		name, _, _ := strings.Cut(scope, " #")
		name, _, _ = strings.Cut(name, " -p ")
		if strings.HasPrefix(name, "local ") {
			name = "aigit test local"
		}
		if name = "`" + name + "`"; !slices.Contains(names, name) {
			names = append(names, name)
		}
	}
	slices.Sort(scopes)
	slices.Sort(names)
	if len(scopes) == 0 {
		return nil
	}
	if !failed {
		return &trouble{Kind: "unknown/" + digest(strings.Join(scopes, "\n")), By: bySession,
			Text: "检查结果未知（" + strings.Join(names, "、") + "），所以先不落。请用 `aigit run -- <原检查命令>` 重跑，确认通过后会自动落地。"}
	}
	return &trouble{Kind: "checks/" + digest(strings.Join(scopes, "\n")), By: bySession,
		Text: "最近一次检查没过（" + strings.Join(names, "、") + "），所以先不落。修好后重跑同样的检查，通过就会落。不修也要落就提交。"}
}

// unfinished 是目录里有没做完的合并或写盘，这时不能申请落地。
func (s snapshot) unfinished() (found []trouble) {
	if s.Unfinished {
		found = append(found, trouble{Kind: "unfinished", By: bySession, Text: "上次写文件中断了。运行 aigit sync 接着做完。"})
	}
	if len(s.Unresolved) > 0 {
		found = append(found, trouble{Kind: "unresolved/" + strings.Join(s.Unresolved, "\n"), By: bySession,
			Text: "还有冲突没解（" + kit.PathList(s.Unresolved, "") + "）。解完运行 aigit sync。"})
	} else if len(s.Pending) > 0 {
		found = append(found, trouble{Kind: "pending/" + strings.Join(s.Pending, "\n"), By: bySession,
			Text: "和主干改到了同一处（" + kit.PathList(s.Pending, "") + "）。运行 aigit merge，解决冲突后运行 aigit sync。"})
	}
	return found
}

// trouble 说一条没落上的请求是怎么回事。
func (q *entry) trouble(base, dir string) trouble {
	if q.active() {
		return trouble{Kind: "queued", By: byCenter}
	}
	var paths []string
	var by, message, code string
	if d := q.Detail; d != nil {
		paths, by, message, code = d.Paths, d.By, d.Message, d.Code
	}
	in := ""
	if len(paths) > 0 {
		in = "（" + kit.PathList(paths, "") + "）"
	}
	switch {
	case q.State == "canceled" && q.Reason == "canceled":
		return trouble{Kind: "canceled/" + q.Version, By: bySession, Text: "排着的落地被取消了，这一版不会再自动落。还要落就运行 aigit land。"}
	case q.State == "canceled":
		return trouble{Kind: "replaced", By: itself, Text: "排着的落地被换掉了"}
	case q.Reason == "conflict":
		// 没合过主干，基线就不变，再撞在同样的文件上是同一件事。
		return trouble{Kind: "conflict/" + base + "/" + strings.Join(paths, "\n"), By: bySession,
			Text: "落地时和主干改到了同一处" + in + "。在 " + dir + " 运行 aigit merge，解决冲突后运行 aigit sync。"}
	case q.Reason == "hook" && !q.broken():
		return trouble{Kind: "hook/" + by + "/" + q.Version, By: bySession,
			Text: "落地前的检查 " + by + " 没通过" + in + "：" + quoted(message) + "。改好后照常结束这一轮，就会重新落。"}
	}
	t := trouble{Kind: "center/" + q.Reason + "/" + code, By: remedies[code], Text: "落地时环境出错：" + quoted(message)}
	if t.By == bySession {
		t.Text += "。处理好以后照常结束这一轮，就会重新落。"
	}
	return t
}

// quoted 转述别的程序的话，太长的截断，免得一次检查的整份输出塞给会话。
func quoted(text string) string {
	const most = 600
	text = strings.TrimRight(strings.TrimSpace(text), "。.")
	if r := []rune(text); len(r) > most {
		return string(r[:most]) + "……"
	}
	return text
}

func (w *work) sayKey() string { return "unlanded/" + digest(w.Dir) }

// finished 是改动已经进了主干，或已经没有改动。没说出去的都不用说了。
func (w *work) finished() error {
	w.Ending, w.Alarm, w.Retry = "", nil, nil
	if len(w.Told) == 0 {
		return nil
	}
	w.Told = nil
	return w.peer.Recall(w.Dir, w.sayKey())
}

// settle 按原因分给会话、人和下一次核对。还没停下的先不说，停下时会再核对一遍。
func (w *work) settle(found []trouble) error {
	if w.Ending == "" {
		return nil
	}
	if w.Retry == nil {
		w.Retry = &retry{Since: time.Now().Unix()}
	}
	overdue, err := w.overdue()
	if err != nil {
		return err
	}
	var kinds, texts, people []string
	again := false
	for _, t := range found {
		switch t.By {
		case bySession:
			kinds, texts = append(kinds, t.Kind), append(texts, t.Text)
			continue
		case byPerson:
			people = append(people, t.Text)
		case itself:
			if overdue {
				people = append(people, t.Text)
			}
		case byCenter:
		}
		again = true
	}
	fresh := slices.ContainsFunc(kinds, func(kind string) bool { return !slices.Contains(w.Told, kind) })
	if fresh {
		heard, err := w.tell(kinds, texts)
		switch {
		case kit.IsCode(err, "closing"):
			return err
		case err != nil:
			// 话没交出去，先给人看，过会儿再说一次。
			people, again = append(people, "没能告诉会话（"+err.Error()+"）。"+strings.Join(texts, " ")), true
			kinds = w.Told
		case !heard:
			people = append(people, "改它的会话已经离开。"+strings.Join(texts, " "))
		}
	}
	if len(kinds) > 0 || !again {
		w.Told = kinds
	}
	if len(people) > 0 {
		w.Alarm = &alarm{Kind: "unlanded", Text: "改动没进主干，要人看一下：" + strings.Join(people, "；"), Since: w.Retry.Since}
	} else if fresh || again {
		w.Alarm = nil
	}
	if !again {
		// 轮到会话动手，它下次停下时再核对。
		w.Ending, w.Retry = "", nil
		return nil
	}
	if err := w.schedule(); err != nil {
		if kit.IsCode(err, "closing") {
			return err
		}
		w.Retry.Due = 0 // 没定成，下一件事来时再定
		if w.Alarm == nil {
			w.Alarm = &alarm{Kind: "unlanded", Text: "改动没进主干，也没能定下再核对的时间：" + err.Error(), Since: w.Retry.Since}
		}
	}
	return nil
}

// tell 说给写这一版的会话，它走了就说给引出收尾的那个。都走了仍留给作者，
// 它回来看得到，heard 是假的，要另外报警。
func (w *work) tell(kinds, texts []string) (heard bool, err error) {
	to := ""
	for _, session := range []string{w.Author, w.Ending} {
		if session == "" || heard {
			continue
		}
		left, err := w.peer.Left(w.Dir, session)
		if err != nil {
			return false, err
		}
		if heard = !left; heard || to == "" {
			to = session
		}
	}
	text := "这次的改动没进主干。" + texts[0]
	if len(texts) > 1 {
		text = fmt.Sprintf("这次的改动没进主干，有 %d 个原因：", len(texts))
		for i, each := range texts {
			text += fmt.Sprintf("\n%d. %s", i+1, each)
		}
	}
	// 编号只由存下的状态和内容决定。说完还没存就中断，重来时底座认得出是同一句。
	err = w.peer.Say(w.Dir, kit.Say{
		To: to, Text: text, Need: "act", When: []any{"turn.end", "idle"}, Wake: true, Key: w.sayKey(),
		ID: fmt.Sprintf("autoland/%s/%d/%s", w.sayKey(), w.Says+1, digest(strings.Join(kinds, "\x00"))),
	})
	if kit.IsCode(err, "no_session") {
		return false, nil
	}
	if err == nil {
		w.Says++
	}
	return heard, err
}

// overdue 是等了太久还没自己好。多久算久和中心的排队警报用同一个设置。
func (w *work) overdue() (bool, error) {
	g, err := kit.DiscoverLocal(w.Dir)
	if err != nil {
		return true, nil // 目录都认不出来了，不会自己好
	}
	limit := int64(1800)
	configured, err := g.Config("aigit.queuealarm")
	if err != nil {
		return false, err
	}
	if configured != nil {
		if limit, err = strconv.ParseInt(*configured, 10, 64); err != nil {
			limit = 1800
		}
	}
	return limit > 0 && time.Now().Unix()-w.Retry.Since >= limit, nil
}

// schedule 定下一次核对：一分钟起，每次翻倍，最多隔一小时。
func (w *work) schedule() error {
	now := time.Now()
	if w.Retry.Due > now.UnixMilli() {
		return nil
	}
	w.Timers++
	w.Retry.Tries++
	w.Retry.Timer = fmt.Sprintf("recheck/%s/%d", digest(w.Dir), w.Timers)
	w.Retry.Due = now.Add(min(time.Minute<<min(w.Retry.Tries-1, 6), time.Hour)).UnixMilli()
	err := w.peer.Call("timer", w.Dir, map[string]any{"id": w.Retry.Timer, "at": w.Retry.Due}, nil)
	if kit.IsCode(err, "conflict") {
		return nil // 上次定好以后没来得及存，那一个照样会到点
	}
	return err
}

// timed 是定的时间到了。不是最近定的那个就不用管。
func timed(p *kit.Peer, e event) error {
	var t struct {
		ID string `json:"id"`
	}
	if err := kit.Decode(e.Data, &t); err != nil {
		return err
	}
	if value(e.Cause) != "autoland" {
		return nil
	}
	w, err := load(p, e)
	if err != nil || w.Retry == nil || w.Retry.Timer != t.ID {
		return err
	}
	return w.recheck(e)
}

// decided 是中心有了结局。只核对正等着它、或还报着警的目录。
func decided(p *kit.Peer, e event) error {
	var d struct {
		Change *string `json:"change" kit:"nullable"`
	}
	if err := kit.Decode(e.Data, &d); err != nil || d.Change == nil {
		return err
	}
	all, err := states(e.Repo)
	if err != nil {
		return err
	}
	for _, st := range all {
		if st.Change != *d.Change || st.Ending == "" && st.Alarm == nil {
			continue
		}
		mine := e
		mine.Dir = st.At
		w, err := load(p, mine)
		if err != nil {
			return err
		}
		if err := w.recheck(mine); err != nil {
			return err
		}
	}
	return nil
}

// recheck 替停下的那个会话再收一次尾。
func (w *work) recheck(e event) error {
	if w.Ending == "" && w.Alarm == nil || w.LastID == e.ID {
		return nil
	}
	if _, err := os.Stat(w.Dir); os.IsNotExist(err) {
		return os.Remove(w.path) // 目录没了，它的改动由中心管
	}
	w.Session, w.Actor = cmp.Or(w.Ending, w.Author), nil
	if err := w.record(nil, job{}, nil, false); err != nil {
		return err
	}
	w.LastID = e.ID
	return w.save()
}

// states 读出这个仓库各目录的状态。读不出的跳过，它自己的事件会报错。
func states(repo string) (all []*state, err error) {
	paths, err := filepath.Glob(filepath.Join(repo, "aigit", "autoland", "*.json"))
	if err != nil {
		return nil, err
	}
	for _, path := range paths {
		if filepath.Base(path) == undoneFile {
			continue
		}
		data, err := os.ReadFile(path)
		if err != nil {
			continue
		}
		if st, err := decodeState(path, data); err == nil {
			all = append(all, st)
		}
	}
	return all, nil
}

// showAlarms 给 aigit status 用，列出要人处理的。
func showAlarms(app *kit.App, g *kit.Git) error {
	all, err := states(g.CommonDir)
	if err != nil {
		return err
	}
	alarms := []map[string]any{}
	var lines []string
	for _, st := range all {
		if _, err := os.Stat(st.At); err != nil || st.Alarm == nil {
			continue
		}
		alarms = append(alarms, map[string]any{"kind": st.Alarm.Kind, "text": st.Alarm.Text, "since": st.Alarm.Since, "dir": st.At})
		lines = append(lines, st.At+"  "+st.Alarm.Text)
	}
	if len(lines) == 0 {
		lines = []string{"没有要人处理的"}
	}
	r, err := plugin.Registration(g)
	if err != nil {
		return err
	}
	app.Say(map[string]any{"ok": true, "alarms": alarms, "installed": r.Complete, "registration": r}, strings.Join(lines, "\n"))
	return nil
}
