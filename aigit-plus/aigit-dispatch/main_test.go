package main

import (
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

func TestHiddenCommandUsageJSON(t *testing.T) {
	repo := kittest.New(t)
	exe := kittest.Program(t, "aigit-dispatch", "aigit-plus/aigit-dispatch")
	for _, test := range []struct {
		args  []string
		usage string
	}{
		{[]string{"run", "--json=false"}, "run --json <IDS>..."},
		{[]string{"run", "-C", ".", "id", "--bad"}, "run -C <目录> <IDS>..."},
		{[]string{"cards-ready", "--bad"}, "cards-ready [OPTIONS]"},
		{[]string{"pre-land", "--json"}, "pre-land [OPTIONS]"},
	} {
		out := repo.Run(repo.Dir, exe, append(test.args, "--json")...)
		message, _ := out.JSON["message"].(string)
		if out.Code != 2 || out.Error() != "usage" || !strings.Contains(message, "\nUsage: aigit-dispatch "+test.usage+"\n") {
			t.Errorf("%v: exit %d, stdout %q, stderr %q", test.args, out.Code, out.Stdout, out.Stderr)
		}
	}
}
