package main

import (
	"bytes"
	"crypto/rand"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"slices"
	"strings"
	"sync"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 登记 aigit-run.before.<名字> = v1 的插件，在排队前、真要跑时、跑完各被叫一次：
// aigit-<名字> before-run --json，标准输入是 notice。约定见 docs/plus/run.md。

const (
	pointPrefix = "aigit-run.before."
	// 短于目录占位的有效期，等它们时占位不会断。
	answerLimit = 10 * time.Second

	atQueued   = "queued"
	atStarting = "starting"
	atFinished = "finished"

	doRun     = "run"
	doReplace = "replace"
	doSkip    = "skip"
)

// notice 是给登记方的话。字段只加不改。
type notice struct {
	Agent     *string  `json:"agent"`
	When      string   `json:"when"`
	ID        string   `json:"id"` // 三次的号相同
	Directory string   `json:"directory"`
	Source    string   `json:"source"`
	Command   []string `json:"command"`   // 实际要跑的
	Requested []string `json:"requested"` // 当初要求的
	Full      *string  `json:"full"`      // 要求照原样跑的理由
	Nested    bool     `json:"nested"`    // 在另一次 aigit run 里面
	// 排好以后才有：占着的目录和名字，同一条命令在各工作目录都相同的键。写法同 jobs。
	Resources  []string `json:"resources"`
	CommandKey *string  `json:"command_key"`
	ExitCode   *int     `json:"exit_code"`
	RunMS      *uint64  `json:"run_ms"`
}

// change 是排队前的回答。By 由这边填。登记方另写的字段原样带进 --json 的 changed。
type change struct {
	By      string   `json:"by" kit:"optional"`
	Do      string   `json:"do"`
	Command []string `json:"command,omitempty" kit:"optional"`
	Note    *string  `json:"note"` // 写空的就不出声

	Rest map[string]jsontext.Value `json:",embed"`
}

func (c *change) said() string {
	if c.Note != nil {
		return *c.Note
	}
	if c.Do == doSkip {
		return "aigit-" + c.By + " 说这次不用跑"
	}
	return "aigit-" + c.By + " 把命令换成：" + showArgs(c.Command)
}

type listeners struct {
	programs map[string]string // 名字对程序
	names    []string
	dir      string
	at       uint64 // 提交时间
	notice   notice
}

func (r *run) listeners() *listeners {
	l := &listeners{programs: map[string]string{}, dir: r.place.dir, at: kit.NowMS(), notice: notice{
		ID: strings.ToLower(rand.Text()), Directory: r.place.dir, Source: r.source, Command: r.argv,
		Requested: r.requested, Full: r.full, Nested: os.Getenv(parentEnv) != "", Resources: []string{},
	}}
	if r.place.git == nil {
		return l
	}
	entries, err := r.place.git.ConfigRegexp(`^aigit-run\.before\.`, false)
	if err != nil {
		warn(kit.AsError(err).Code, "读不出 %s<名字> 的登记，照原样跑：%v", pointPrefix, err)
	}
	versions := map[string]string{} // 后面的配置盖过前面的，写空的就是不要
	for _, e := range entries {
		versions[strings.TrimPrefix(e.Key, pointPrefix)] = strings.TrimSpace(e.Value)
	}
	if len(versions) == 0 {
		return l
	}
	plugins := r.place.git.Plugins()
	for name, version := range versions {
		switch program := plugins.Find(name); {
		case version == "":
		case version != "v1":
			warn("before_version", "不支持 %s%s = %s，这次不问它，可用的是 v1", pointPrefix, name, version)
		case program == "":
			warn("before_missing", "登记了 %s%s，但找不到程序 aigit-%s，这次不问它", pointPrefix, name, name)
		default:
			l.programs[name] = program
			l.names = append(l.names, name)
		}
	}
	slices.Sort(l.names)
	return l
}

// queued 问各家要不要改。只有一家要改才照它的，几家都要改就谁的也不用，报出来。
func (l *listeners) queued() *change {
	var changes []*change
	for i, data := range l.tell(atQueued) {
		if data == nil {
			continue
		}
		c := &change{}
		err := kit.Checked(data, c, "aigit-"+l.names[i]+" before-run")
		c.By = l.names[i]
		if err == nil && !slices.Contains([]string{doRun, doReplace, doSkip}, c.Do) {
			err = kit.Errorf("before_answer", "do 写成 %s、%s 或 %s", doRun, doReplace, doSkip)
		}
		if err == nil && c.Do == doReplace && len(c.Command) == 0 {
			err = kit.Errorf("before_answer", "要换命令却没有给出 command")
		}
		if err != nil {
			warn(kit.AsError(err).Code, "aigit-%s 的回答用不了，照原样跑：%v", c.By, err)
		} else if c.Do != doRun {
			changes = append(changes, c)
		}
	}
	if len(changes) == 0 {
		return nil
	}
	if len(changes) > 1 {
		var names []string
		for _, c := range changes {
			names = append(names, "aigit-"+c.By)
		}
		warn("before_conflict", "%s 都要改这条命令，这次谁的也不用，照原样跑", strings.Join(names, "、"))
		return nil
	}
	if changes[0].Do == doReplace {
		l.notice.Command = changes[0].Command
	}
	return changes[0]
}

func (l *listeners) starting() { l.tell(atStarting) }

func (l *listeners) finished(code int, elapsed time.Duration) {
	ms := uint64(elapsed.Milliseconds())
	l.notice.ExitCode, l.notice.RunMS = &code, &ms
	l.tell(atFinished)
}

// tell 同时告诉各家，按 names 的次序给出回答。出错或超时的是空的，只说一声。
func (l *listeners) tell(when string) [][]byte {
	l.notice.When = when
	answers := make([][]byte, len(l.names))
	if len(l.names) == 0 {
		return answers
	}
	input, err := json.Marshal(l.notice)
	if err != nil {
		warn("json", "%v", err)
		return answers
	}
	var all sync.WaitGroup
	for i, name := range l.names {
		all.Go(func() {
			answer, err := l.call(l.programs[name], input)
			if err != nil {
				warn(kit.AsError(err).Code, "aigit-%s 没处理好这次通知（%s），命令不受影响：%v", name, when, err)
				return
			}
			answers[i] = answer
		})
	}
	all.Wait()
	return answers
}

// call 叫一家。它写到标准错误的话直接给用户看。
func (l *listeners) call(program string, input []byte) ([]byte, error) {
	cmd := kit.Command(l.dir, program, "before-run", "--json")
	var answer bytes.Buffer
	cmd.Stdin, cmd.Stdout, cmd.Stderr = bytes.NewReader(input), &answer, os.Stderr
	cmd.WaitDelay = 200 * time.Millisecond // 它留下的后台进程拿着管道时不陪着等
	group, err := kit.StartGroup(cmd)
	if err != nil {
		return nil, err
	}
	defer group.Close()
	select {
	case <-group.Done():
	case <-time.After(answerLimit):
		if err := group.Finish(0); err != nil {
			return nil, err
		}
		return nil, kit.Errorf("before_timeout", "%d 秒内没有回答，已停掉它", int(answerLimit.Seconds()))
	}
	state, err := group.Wait()
	if err != nil && state == nil {
		return nil, err
	}
	if !state.Success() {
		if failed := kit.Checked(answer.Bytes(), &map[string]any{}, program); failed != nil {
			return nil, failed
		}
		return nil, kit.Errorf("before_exit", "%s", kit.ExitStatus(state))
	}
	return answer.Bytes(), nil
}
