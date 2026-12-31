package main

import (
	"path/filepath"
	"reflect"
	"sync"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

// 一张卡的不同字段由多个命令同时修改。检查磁盘上的整张卡，单看每次回答不能发现覆盖。
func TestConcurrentEditsKeepEveryField(t *testing.T) {
	r := kittest.New(t)
	r.Install("aigit-card", kittest.Program(t, "aigit-card", "aigit-plus/aigit-card"))
	r.Git("commit", "--allow-empty", "-qm", "initial")
	r.Aigit("init")
	created := r.Aigit("card", "new", "--goal", "original")
	id := created["card"].(object)["id"].(string)
	start := make(chan struct{})
	var group sync.WaitGroup
	for _, flag := range []string{"goal", "plan", "bound", "file", "done-when", "alters", "test-change"} {
		group.Go(func() {
			<-start
			out := r.Run(r.Dir, "aigit-card", "edit", id, "--"+flag, flag, "--json")
			if out.Code != 0 || out.JSON["ok"] != true {
				t.Errorf("%s: %s %s", flag, out.Stdout, out.Stderr)
			}
		})
	}
	close(start)
	group.Wait()
	got, err := readCard(filepath.Join(r.Dir, ".git", "aigit", "card"), id)
	if err != nil {
		t.Fatal(err)
	}
	want := plan{
		Goal:     ptr("goal"),
		Plan:     ptr("plan"),
		Bounds:   []string{"bound"},
		Files:    []string{"file"},
		DoneWhen: ptr("done-when"),
		Alters:   []string{"alters"},
		Tests:    []string{"test-change"},
		After:    []string{},
	}
	if got.Revision != 7 || !reflect.DeepEqual(got.plan, want) {
		t.Fatalf("revision %d, plan %s", got.Revision, encode(got.plan))
	}
}
