package main

import (
	"os"
	"strings"
	"testing"
)

func ran(key string, ms, finished uint64) sample {
	s := sample{CommandKey: key, Source: "run", Program: "x", FinishedAtMS: finished}
	if ms > 0 {
		s.RunMS = &ms
	}
	return s
}

func note(t *testing.T, home string, s sample) {
	t.Helper()
	if err := record(home, s); err != nil {
		t.Fatal(err)
	}
}

func TestTheNewestRunWeighsTwiceAsMuchAndUnfinishedOnesDoNotCount(t *testing.T) {
	home := t.TempDir()
	if estimate(home, "a") != nil {
		t.Fatal("没跑过就没有估计")
	}
	note(t, home, ran("a", 100, 1))
	equal(t, *estimate(home, "a"), 100)
	note(t, home, ran("a", 200, 3))
	note(t, home, ran("a", 0, 2))
	note(t, home, ran("b", 7, 4))
	equal(t, *estimate(home, "a"), 167)
	equal(t, *estimate(home, "b"), 7)
	last, err := latest(home, 3)
	if err != nil || len(last) != 3 {
		t.Fatal(last, err)
	}
	for i, want := range []uint64{4, 3, 2} {
		equal(t, last[i].FinishedAtMS, want)
	}
}

func TestABrokenLastLineIsSkippedAndTheFileStaysShort(t *testing.T) {
	home := t.TempDir()
	note(t, home, ran("a", 100, 1))
	file, err := os.OpenFile(historyFile(home), os.O_APPEND|os.O_WRONLY, 0)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := file.WriteString(`{"command_key":"a","sou`); err != nil {
		t.Fatal(err)
	}
	if err := file.Close(); err != nil {
		t.Fatal(err)
	}
	equal(t, *estimate(home, "a"), 100)
	note(t, home, ran("a", 100, 2))
	last, err := latest(home, 10)
	if err != nil || len(last) != 2 {
		t.Fatal(last, err)
	}

	long := ran("long", 5, 3)
	long.Program = strings.Repeat("x", maxHistory/8)
	for range 12 {
		note(t, home, long)
	}
	note(t, home, ran("new", 9, 4))
	info, err := os.Stat(historyFile(home))
	if err != nil || info.Size() > maxHistory {
		t.Fatal(info.Size(), err)
	}
	equal(t, *estimate(home, "new"), 9)
	equal(t, *estimate(home, "long"), 5)
}
