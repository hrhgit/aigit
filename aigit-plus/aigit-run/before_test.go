//go:build unix

package main

import (
	"fmt"
	"path/filepath"
	"strings"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// listener 登记一个假插件：记下每次通知，排队前照 answer 回答。
func (l *lab) listener(name, answer string) {
	l.t.Helper()
	l.script("aigit-"+name, `[ "$*" = "before-run --json" ] || exit 9
notice=$(cat)
printf '%s\n' "$notice" >> "$HOME/`+name+`.log"
case "$notice" in *'"when":"queued"'*) `+answer+` ;; esac
`)
	l.Git("config", "aigit-run.before."+name, "v1")
}

func (l *lab) notices(name string) []notice {
	l.t.Helper()
	var all []notice
	for line := range strings.Lines(l.read(name + ".log")) {
		var n notice
		if err := kit.Decode([]byte(line), &n); err != nil {
			l.t.Fatal(line, err)
		}
		all = append(all, n)
	}
	return all
}

func TestAListenerCanReplaceTheCommandAndIsToldWhenItRunsAndEnds(t *testing.T) {
	l := newLab(t)
	l.Env = append(l.Env, "AIGIT_AGENT=codex/one")
	l.listener("narrow", `printf '{"ok":true,"do":"replace","command":["sh","-c","echo less; exit 3"],"note":"只跑改到的"}'`)
	out := l.Run(l.Dir, "aigit-run", "--full", "为什么", "--", "sh", "-c", "echo all")
	equal(t, out.Code, 3, out)
	equal(t, out.Stdout, "less\n")
	equal(t, trimmed(out.Stderr), "只跑改到的")
	told := l.notices("narrow")
	equal(t, len(told), 3)
	for i, when := range []string{atQueued, atStarting, atFinished} {
		equal(t, told[i].When, when)
		equal(t, told[i].ID, told[0].ID)
		equal(t, told[i].Directory, l.Dir)
		equal(t, *told[i].Full, "为什么")
		equal(t, told[i].Nested, false)
		equal(t, strings.Join(told[i].Requested, " "), "sh -c echo all")
	}
	equal(t, told[0].Command[2], "echo all")
	equal(t, told[1].Command[2], "echo less; exit 3")
	equal(t, told[0].CommandKey, nil)
	equal(t, told[0].Agent, nil)
	equal(t, *told[1].Agent, "codex/one")
	equal(t, *told[2].Agent, "codex/one")
	equal(t, *told[1].CommandKey, l.recent()[0]["command_key"].(string))
	equal(t, told[1].ExitCode, nil)
	equal(t, *told[2].ExitCode, 3)
	if told[2].RunMS == nil {
		t.Fatal(told[2])
	}
	out = l.Run(l.Dir, "aigit-run", "--json", "--", "sh", "-c", "echo all")
	changed, _ := out.JSON["changed"].(map[string]any)
	equal(t, changed["by"], any("narrow"), out)
	equal(t, changed["do"], any("replace"))
}

func TestAListenerCanSayThereIsNothingToRun(t *testing.T) {
	l := newLab(t)
	l.listener("narrow", `printf '{"ok":true,"do":"skip","note":"没有改到"}'`)
	out := l.Run(l.Dir, "aigit-run", "--json", "--", "sh", "-c", `touch "$HOME/ran"`)
	equal(t, out.Code, 0, out)
	equal(t, out.JSON["ok"], any(true))
	equal(t, out.JSON["passed"], nil)
	equal(t, out.JSON["exit_code"], nil)
	equal(t, out.JSON["changed"].(map[string]any)["note"], any("没有改到"))
	equal(t, l.has("ran"), false)
	equal(t, len(l.notices("narrow")), 1)
	out = l.Run(l.Dir, "aigit-run", "--", "sh", "-c", `touch "$HOME/ran"`)
	equal(t, out.Stdout, "没有改到\n")
	equal(t, out.Stderr, "")
}

// 换来的命令认不出目录，仍占原来那条要的。空的说明不出声，另写的字段原样带出来。
func TestAReplacementKeepsTheOutputOfTheOriginalCommand(t *testing.T) {
	l := newLab(t)
	l.listener("wrap", `printf '{"ok":true,"do":"replace","command":["sh","-c","echo wrapped"],"note":"","cut":{"left":[1]}}'`)
	out := l.Run(l.Dir, "aigit-run", "--json", "--", "cargo", "build", "--target-dir", "out")
	equal(t, out.Code, 0, out)
	equal(t, out.Stderr, "wrapped\n")
	equal(t, fmt.Sprint(out.JSON["changed"].(map[string]any)["cut"]), "map[left:[1]]")
	told := l.notices("wrap")
	equal(t, len(told[0].Resources), 0)
	equal(t, strings.Join(told[2].Resources, " "), buildDir(filepath.Join(l.Dir, "out")))
}

func TestTheCommandRunsAsAskedWhenListenersDisagreeOrFail(t *testing.T) {
	l := newLab(t)
	runs := func(want string) {
		t.Helper()
		out := l.Run(l.Dir, "aigit-run", "--", "sh", "-c", "echo as asked")
		equal(t, out.Code, 0, out)
		equal(t, out.Stdout, "as asked\n")
		if !strings.Contains(out.Stderr, want) {
			t.Fatalf("应当提到 %q：%s", want, out.Stderr)
		}
	}
	l.listener("one", `printf '{"ok":true,"do":"skip"}'`)
	l.listener("two", `printf '{"ok":true,"do":"replace","command":["false"]}'`)
	runs("aigit-one、aigit-two 都要改")
	l.Git("config", "aigit-run.before.one", "v2")
	l.Git("config", "aigit-run.before.two", "")
	runs("不支持 aigit-run.before.one = v2")
	l.Git("config", "--unset", "aigit-run.before.one")
	l.listener("two", `printf '{"ok":false,"error":"broken","message":"坏了"}'; exit 1`)
	runs("坏了")
	l.listener("two", `printf '{"ok":true,"do":"later"}'`)
	runs("do 写成")
	l.Git("config", "--unset", "aigit-run.before.two")
	l.Git("config", "aigit-run.before.gone", "v1")
	runs("找不到程序 aigit-gone")
}

func TestASlowListenerIsStoppedAndTheCommandStillRuns(t *testing.T) {
	l := newLab(t)
	l.listener("slow", `echo $$ > "$HOME/slow.pid"; sleep 60`)
	out := l.Run(l.Dir, "aigit-run", "--", "sh", "-c", "echo as asked")
	equal(t, out.Code, 0, out)
	equal(t, out.Stdout, "as asked\n")
	if !strings.Contains(out.Stderr, "没有回答") {
		t.Fatal(out.Stderr)
	}
	equal(t, kit.ProcessAlive(l.pidIn("slow.pid")), false)
}

// 编译后清旧结果只在最外层做，里面的要认得出来。
func TestOnlyTheInnerRunIsMarkedNested(t *testing.T) {
	l := newLab(t)
	l.listener("watch", `printf '{"ok":true,"do":"run"}'`)
	out := l.Run(l.Dir, "aigit-run", "--", "aigit", "run", "--", "true")
	equal(t, out.Code, 0, out)
	equal(t, out.Stderr, "")
	nested := map[string]int{}
	for _, n := range l.notices("watch") {
		equal(t, n.Nested, n.Command[0] == "true", n.When)
		nested[n.ID]++
	}
	equal(t, len(nested), 2)
}
