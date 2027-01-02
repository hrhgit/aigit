package main

import "testing"

func TestIntercept(t *testing.T) {
	for _, cmd := range []string{"echo 'cargo test'", "git status", "cargo fmt", "cargo nextest list", "cargo-nextest nextest list", "cargo test --help", "npm test:unit", "python app.py", "go testdata", "lake env cargo test", "aigit test local", "aigit-run -- cargo build", "sh -c 'cargo test'", "timeout 60 cargo check", "time cargo test", "cd sub && cargo test", "cargo build && cargo test", "cargo test; pwd", "cargo test\nwhoami", "cargo test | tail", "cargo test > log", "cargo test &", "cargo test -- \"$(echo hi)\"", "cargo check 'oops", "pytest # comment", "env -C sub go test", "env -i cargo build", "env VAR=$words cargo check", "PATH=/other cargo test", "TMPDIR=/tmp cargo test", "AIGIT_RUN_PARENT=x cargo test"} {
		if got := queuedCommand(cmd); got != "" {
			t.Errorf("%q => %q", cmd, got)
		}
	}
	for _, prefix := range []string{"", "  FOO='x y' ", "env FOO='two words' ", "AIGIT_TEST_LONG=1 "} {
		for _, command := range queuedChecks {
			body := command + " 'a | b' foo\\ "
			got := queuedCommand(prefix + body)
			if got != prefix+"aigit run -- "+body || queuedCommand(got) != "" {
				t.Errorf("%q => %q", prefix+body, got)
			}
		}
	}
}
