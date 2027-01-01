package main

import (
	"bytes"
	"encoding/json"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

func TestReceiveKeepsUsableVersionUntilBaseArrives(t *testing.T) {
	lab := kittest.New(t)
	lab.Install("aigit-versions", kittest.Program(t, "aigit-versions", "aigit-pro/aigit-versions"))
	lab.Write(filepath.Join(lab.Dir, "draft.txt"), "base\n")
	lab.Git("add", ".")
	lab.Git("commit", "-qm", "base")
	lab.Aigit("init")
	main := lab.Git("rev-parse", "refs/aigit/main")
	tree := lab.Git("rev-parse", main+"^{tree}")

	run := func(program string, input []byte, args ...string) []byte {
		t.Helper()
		cmd := lab.Command(lab.Dir, program, args...)
		cmd.Stdin = bytes.NewReader(input)
		var stderr bytes.Buffer
		cmd.Stderr = &stderr
		out, err := cmd.Output()
		if err != nil {
			t.Fatalf("%s %v: %s %s %v", program, args, out, stderr.String(), err)
		}
		return out
	}
	encode := func(v any) []byte {
		t.Helper()
		raw, err := json.Marshal(v)
		if err != nil {
			t.Fatal(err)
		}
		return raw
	}
	commit := func(tree, base, message string) string {
		return lab.Git("commit-tree", tree, "-p", base, "-m", message)
	}
	anotherBase := commit(tree, main, "new trunk")
	lab.Write(filepath.Join(lab.Dir, "draft.txt"), "usable draft\n")
	lab.Git("add", "draft.txt")
	draftTree := lab.Git("write-tree")
	first, second := "abcdef0123456701", "abcdef0123456702"
	v1 := commit(draftTree, main, "draft\n\nAigit-Change: "+first)
	v2 := commit(draftTree, main, "same content\n\nAigit-Change: "+second)
	lab.Write(filepath.Join(lab.Dir, "draft.txt"), "after missing base\n")
	lab.Git("add", "draft.txt")
	newTree := lab.Git("write-tree")
	next := commit(newTree, anotherBase, "newer draft\n\nAigit-Change: "+first)

	writeSheet := func(seq int, paused bool, changes map[string]multi.ChangeEntry, pins []string) string {
		t.Helper()
		var parts []string
		if len(changes)+len(pins) > 0 {
			offer := multi.Offer{Changes: changes, Landed: map[string]multi.LandedEntry{}, Pins: pins}
			part := "tree " + tree + "\n" +
				"author Fixture <fixture@example.invalid> 1700000000 +0000\n" +
				"committer Fixture <fixture@example.invalid> 1700000000 +0000\n" +
				"aigit-part " + string(encode(offer)) + "\n\nfixture\n"
			oid := run("git", []byte(part), "hash-object", "-w", "-t", "commit", "--stdin")
			parts = append(parts, strings.TrimSpace(string(oid)))
		} else {
			parts = []string{}
		}
		raw := encode(map[string]any{
			"format": 2, "machine": "source", "name": "source", "site": "local",
			"seq": seq, "written": seq, "branch": "main", "main": main,
			"synced_shared": main, "merge_rules": "", "versions": parts, "drafts_paused": paused,
		})
		blob := run("git", raw, "hash-object", "-w", "--stdin")
		entry := "100644 blob " + strings.TrimSpace(string(blob)) + "\tmanifest.json\n"
		manifestTree := run("git", []byte(entry), "mktree")
		return lab.Git("commit-tree", strings.TrimSpace(string(manifestTree)), "-m", "sheet")
	}
	receive := func(sources map[string]string, targets ...[2]string) multi.Received {
		t.Helper()
		raw := encode(map[string]any{
			"protocol": 1, "op": "receive", "machine": "receiver", "main": main,
			"remote": "origin", "sources": sources, "targets": targets,
		})
		out := run("aigit-versions", raw, "multi-facts", "--json")
		var reply struct {
			Result multi.Received
			OK     bool
		}
		if err := json.Unmarshal(out, &reply); err != nil || !reply.OK {
			t.Fatalf("receive: %s (%v)", out, err)
		}
		return reply.Result
	}
	checkLatest := func(id, oid, content string) {
		t.Helper()
		out := run("aigit", encode(map[string]any{"protocol": 2, "op": "changes", "ids": []string{id}}), "request")
		var reply struct {
			Changes []multi.Change
		}
		if err := json.Unmarshal(out, &reply); err != nil || len(reply.Changes) != 1 ||
			reply.Changes[0].Latest == nil || reply.Changes[0].Latest.Commit != oid {
			t.Fatalf("change %s expected %s: %s (%v)", id, oid, out, err)
		}
		if got := lab.Git("show", "refs/aigit/v/"+id+"/"+oid+":draft.txt"); got != content {
			t.Fatalf("change %s file: %q", id, got)
		}
	}
	apply := func(oid string) multi.Received {
		t.Helper()
		return receive(map[string]string{"source": oid}, [2]string{"source", oid})
	}

	initial := writeSheet(1, false, map[string]multi.ChangeEntry{first: {Latest: &v1}, second: {Latest: &v2}}, []string{v1})
	// 损坏的另一台现状单不会挡住两份共基线、共文件内容的草稿，也不会重排结果。
	bad := strings.Repeat("1", len(main))
	accepted := map[string]string{"source": initial, "bad": bad}
	got := receive(accepted, [2]string{"source", initial}, [2]string{"bad", bad})
	if want := [][2]string{{first, v1}, {second, v2}}; !slices.Equal(got.Published, want) ||
		len(got.Errors) != 1 || got.Errors[0].Machine != "bad" || got.Updates[0][0] != "source" {
		t.Fatalf("first receive: %+v", got)
	}
	checkLatest(first, v1, "usable draft")
	checkLatest(second, v2, "usable draft")

	changes := map[string]multi.ChangeEntry{first: {Latest: &next}, second: {Latest: &v2}}
	parentObject := filepath.Join(lab.Dir, ".git", "objects", anotherBase[:2], anotherBase[2:])
	saved, err := os.ReadFile(parentObject)
	if err != nil {
		t.Fatal(err)
	}
	if err = os.Remove(parentObject); err != nil {
		t.Fatal(err)
	}
	waiting := writeSheet(2, false, changes, []string{v1})
	if got = apply(waiting); got.Waiting != 1 || len(got.Published)+len(got.Closed) != 0 {
		t.Fatalf("waiting: %+v", got)
	}
	checkLatest(first, v1, "usable draft")
	prefix := "refs/aigit/remote/origin/v/"
	waitRef := prefix + first + "/" + next
	pinRef := prefix + "pin-source/" + v1
	checkRefs := func(names ...string) {
		t.Helper()
		actual := strings.Fields(lab.Git("for-each-ref", "--format=%(refname)", prefix))
		if !slices.Equal(actual, names) {
			t.Fatalf("refs: %v, want %v", actual, names)
		}
	}
	checkRefs(waitRef, pinRef)
	paused := writeSheet(3, true, nil, nil)
	apply(paused)
	checkRefs(waitRef, pinRef)
	checkLatest(first, v1, "usable draft")
	// 只处理已被接受的单子，晚到的原单不应解除暂停。
	got = receive(map[string]string{"source": paused}, [2]string{"source", waiting})
	if len(got.Updates)+len(got.Published)+len(got.Closed) != 0 {
		t.Fatalf("late sheet: %+v", got)
	}
	checkRefs(waitRef, pinRef)

	if err = os.WriteFile(parentObject, saved, 0o444); err != nil {
		t.Fatal(err)
	}
	run("aigit", encode(map[string]any{"protocol": 2, "op": "advance", "commit": anotherBase}), "request")
	main = lab.Git("rev-parse", "refs/aigit/main")
	resumed := writeSheet(4, false, changes, nil)
	if got = apply(resumed); got.Waiting != 0 || !slices.Equal(got.Published, [][2]string{{first, next}}) {
		t.Fatalf("resumed: %+v", got)
	}
	checkLatest(first, next, "after missing base")
	checkLatest(second, v2, "usable draft")
	checkRefs()
}
