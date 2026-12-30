package main

import "testing"

func TestProcFields(t *testing.T) {
	state, ppid, ticks, err := procStat("1234 (my (weird) proc) R 567 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 987654 999")
	if err != nil || state != "R" || ppid != 567 || ticks != 987654 {
		t.Fatal(state, ppid, ticks, err)
	}
	boot, err := bootTime("cpu 1 2\nbtime 1700000000\n")
	if err != nil || boot != 1700000000 {
		t.Fatal(boot, err)
	}
	if !wslVersion("Linux version 5.15.0-Microsoft") || wslVersion("Linux version 6.8.0-generic") {
		t.Fatal("WSL")
	}
	for line, want := range map[string]string{
		"55aa-55bb r-xp 00000000 08:30 100 /usr/bin/my app":                "/usr/bin/my app",
		"55bb-55cc rw-p 00000000 00:00 0   [heap]":                         "",
		"7f00-7f01 r--p 00000000 08:30 200 /tmp/cache/libfoo.so (deleted)": "/tmp/cache/libfoo.so",
	} {
		if got := mappedFile(line); got != want {
			t.Errorf("%q != %q", got, want)
		}
	}
}
