package main

import (
	"fmt"
	"path/filepath"
	"slices"
	"testing"
	"time"
)

// 按取号次序写出队列的样子，不轮询也不睡。

func item(order uint64, parent *job, state string, resources ...string) *job {
	id := fmt.Sprintf("job-%d", order)
	j := &job{ID: id, Root: id, Order: order, SubmittedAtMS: 1, State: state, Resources: resources}
	if parent != nil {
		j.Parent, j.Root = &parent.ID, parent.Root
	}
	return j
}

// pending 是新来的，estimated 是 0 时用时未知。
func pending(order, submitted, estimated uint64, resource string) *job {
	j := item(order, nil, waitingState, resource)
	j.SubmittedAtMS = submitted
	if estimated > 0 {
		j.EstimatedMS = &estimated
	}
	return j
}

func selected(t *testing.T, jobs []*job, want ...uint64) {
	t.Helper()
	var got []uint64
	for _, j := range jobs {
		if j.State == waitingState && canStart(j, jobs) {
			got = append(got, j.Order)
		}
	}
	if !slices.Equal(got, want) {
		t.Errorf("能开始的是 %v，应当是 %v", got, want)
	}
}

func TestEverythingWithItsOwnOutputStartsAtOnce(t *testing.T) {
	var jobs []*job
	var all []uint64
	for i := range uint64(20) {
		jobs = append(jobs, pending(i, 100, 1000-i, fmt.Sprintf("out-%d", i)))
		all = append(all, i)
	}
	selected(t, append(jobs, item(20, nil, runningState, "busy")), all...)
}

func TestAShorterJobGoesFirstUntilTheOlderOneHasWaitedOutTheDifference(t *testing.T) {
	for _, c := range []struct{ arrival, winner uint64 }{{110, 1}, {189, 1}, {190, 0}, {191, 0}} {
		selected(t, []*job{pending(0, 100, 100, "X"), pending(1, c.arrival, 10, "X")}, c.winner)
	}
}

func TestAnUnknownDurationCountsAsTypicalAndTiesGoToTheEarlierTicket(t *testing.T) {
	slow, typical := pending(0, 100, 1000, "X"), pending(2, 100, 20, "X")
	quick, unknown := pending(3, 100, 10, "X"), pending(1, 100, 0, "X")
	selected(t, []*job{slow, unknown, quick}, 3)
	selected(t, []*job{slow, unknown, typical, quick}, 3)
	selected(t, []*job{pending(0, 110, 0, "X"), pending(1, 100, 0, "X")}, 1)
	selected(t, []*job{pending(0, 100, 0, "X"), pending(1, 100, 0, "X")}, 0)
}

func TestAShortNewJobCannotDisplaceANestedRequest(t *testing.T) {
	parent, short := item(0, nil, runningState, "X"), pending(1, 101, 1, "Y")
	child := item(2, parent, waitingState, "Y")
	child.SubmittedAtMS = 102
	long := uint64(1000)
	child.EstimatedMS = &long
	selected(t, []*job{parent, short, child}, 2)
}

func TestCrossingOutputsLetOneSideFinishBeforeTheOtherResumes(t *testing.T) {
	a, b := item(0, nil, runningState, "X"), item(1, nil, runningState, "Y")
	ay, bx := item(2, a, waitingState, "Y"), item(3, b, waitingState, "X")
	check := func(j *job, want bool, jobs ...*job) {
		t.Helper()
		equal(t, canStart(j, jobs), want, j.ID)
	}
	check(ay, false, a, b)
	check(bx, true, a, b, ay)
	bx.State = runningState
	check(ay, false, a, b, ay, bx)
	check(ay, false, a, b, ay)
	check(ay, true, a, ay)
}

func TestSiblingsQueueForTheSameOutput(t *testing.T) {
	for _, name := range []string{"build:X", "worktree:X", "needs:X"} {
		parent, peer := item(0, nil, runningState, name), item(1, nil, waitingState, name)
		first, next := item(2, parent, waitingState, name), item(3, parent, waitingState, name)
		other := item(4, parent, waitingState, "Y")
		jobs := []*job{parent, peer, first}
		equal(t, canStart(first, jobs), true)
		equal(t, canStart(peer, jobs), false)
		equal(t, canStart(next, jobs), false)
		first.State = runningState
		equal(t, canStart(next, jobs), false)
		equal(t, canStart(other, jobs), true)
		equal(t, canStart(next, jobs[:2]), true)
	}
}

func TestAncestorsKeepTheirOutputsAgainstUnrelatedWork(t *testing.T) {
	outer := item(0, nil, runningState, "X")
	middle := item(1, outer, runningState, "Y")
	peer := item(2, nil, waitingState, "X")
	inner := item(3, middle, waitingState, "X")
	jobs := []*job{outer, middle, peer, inner}
	equal(t, canStart(peer, jobs), false)
	equal(t, canStart(inner, jobs), true)
	equal(t, canStart(item(4, nil, waitingState, "Y"), jobs), false)
	equal(t, canStart(peer, jobs[:3]), false, "最里面的退了，外层还在用")
	equal(t, canStart(peer, nil), true)
}

func TestANestedChildDoesNotReleaseItsParentsOutputToASibling(t *testing.T) {
	root := item(0, nil, runningState, "root")
	first := item(1, root, runningState, "X")
	sibling, child := item(2, root, waitingState, "X"), item(3, first, waitingState, "Y")
	jobs := []*job{root, first, sibling, child}
	equal(t, canStart(sibling, jobs), false)
	equal(t, canStart(child, jobs), true)
}

// 一次要几样时全空着才开始。没轮到的先把每一样都占上，免得一直被后来的越过。
func TestSeveralNamesAreTakenTogether(t *testing.T) {
	busy := item(0, nil, runningState, "X")
	both := item(1, nil, waitingState, "X", "Y")
	selected(t, []*job{busy, both, item(2, nil, waitingState, "Y"), item(3, nil, waitingState, "Z")}, 3)
	selected(t, []*job{both, item(2, nil, waitingState, "Y")}, 1)
}

func TestNextestAndCargoAgreeOnLiteralOutputs(t *testing.T) {
	t.Setenv("CARGO_TARGET_DIR", "env")
	p := place{dir: t.TempDir()}
	want := p.writes([]string{"cargo-nextest", "nextest", "run", "--target-dir", "my output"})
	equal(t, want, buildDir(filepath.Join(p.dir, "my output")))
	equal(t, p.writes([]string{"cargo-nextest", "nextest", "run", "--workspace", "--profile", "ci", "--no-tests=pass"}),
		p.writes([]string{"cargo", "test"}))
	for _, script := range []string{
		"cargo check --target-dir 'my output'",
		`cargo nextest run --target-dir="my output"`,
		"cargo-nextest nextest run --target-dir='my output' -E 'test(foo) & test(bar)'",
	} {
		equal(t, p.scriptWrites(script), want, script)
	}
	for _, script := range []string{
		"cargo build",
		"cargo-nextest nextest run --workspace --profile ci --no-tests=pass",
		"cargo test -- --target-dir other",
		"cargo build && cargo check --target-dir other",
		"cargo check --target-dir \"$OUTPUT\"",
		"cargo check --target-dir 'unfinished",
	} {
		equal(t, p.scriptWrites(script), buildDir(filepath.Join(p.dir, "env")), script)
	}
	equal(t, p.scriptWrites("go test ./..."), workDir(p.dir))
	for _, argv := range [][]string{{"sh", "-c", "go vet"}, {"aigit-readfs", "run", "--out", "x", "--", "/bin/sh", "-c", "go vet"}} {
		script, _ := shellScript(argv)
		equal(t, script, "go vet", argv)
	}
	equal(t, p.writes([]string{"make"}), workDir(p.dir))
	for _, argv := range [][]string{{"sh", "-c", "cargo build"}, {"go", "vet"}, {"cargo", "--version"}} {
		equal(t, p.writes(argv), "", argv)
	}
}

func TestEveryDoublingOfTheRunTimeLowersThePriorityOnce(t *testing.T) {
	for secs, want := range map[int]int{0: 0, 9: 0, 10: 2, 29: 2, 30: 4, 70: 6, 5110: 18, 10230: 19, 1000000: 19} {
		equal(t, niceAfter(time.Duration(secs)*time.Second), want, secs)
	}
}

func TestFailedRenewalsRetrySoonAndOnlyARealGapCounts(t *testing.T) {
	start := time.Now()
	at := func(secs int) time.Time { return start.Add(time.Duration(secs) * time.Second) }
	l := lease{heldAt: start}
	equal(t, l.due(at(4)), false)
	equal(t, l.due(at(5)), true)
	l.failedAt = at(5)
	equal(t, l.due(at(5)), false)
	equal(t, l.due(at(6)), true)
	l.renewed(at(13), at(14))
	equal(t, l.lapsed, false)
	equal(t, l.due(at(17)), false)
	l.check(at(27))
	equal(t, l.lapsed, false)
	l.renewed(at(28), at(28)) // 再占上也补不回没占的那一段
	l.check(at(29))
	equal(t, l.lapsed, true)
}
