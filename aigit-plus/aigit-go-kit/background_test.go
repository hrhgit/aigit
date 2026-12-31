package kit

import (
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

func TestBackgroundSamples(t *testing.T) {
	var cases struct {
		Daemon       [2]string `json:"daemon"`
		Program      [2]string `json:"program"`
		Clear        []string  `json:"clear"`
		Registration []struct {
			Pairs  [][2]string `json:"pairs"`
			Result any         `json:"result"`
		} `json:"registration"`
		Initial      string   `json:"initial"`
		Replacements [][2]any `json:"replacements"`
	}
	readSample(t, "background.json", &cases)
	equal(t, hookVars, cases.Clear)
	dir := t.TempDir()
	if err := exec.Command("git", "init", "-q", dir).Run(); err != nil {
		t.Fatal(err)
	}
	git, err := Discover(dir)
	if err != nil {
		t.Fatal(err)
	}
	if changed, err := git.Daemon("card", true); err != nil || !changed {
		t.Fatalf("登记失败：%v", err)
	}
	values, err := git.ConfigAll(cases.Daemon[0], true)
	if err != nil {
		t.Fatal(err)
	}
	equal(t, values, []string{cases.Daemon[1]})
	for _, c := range cases.Registration {
		var entries []ConfigEntry
		for _, p := range c.Pairs {
			entries = append(entries, ConfigEntry{p[0], p[1]})
		}
		configs := []ConfigEntry{{"aigit-card.ready.dispatch", "v1"}}
		result := checkRegistration("dispatch", []Point{Status}, "aigit dispatch install", configs, entries)
		equal(t, plain(t, result), c.Result)
	}
	path := filepath.Join(dir, "program")
	if err := WriteAtomic(path, []byte(cases.Initial)); err != nil {
		t.Fatal(err)
	}
	if err := git.SetConfig(cases.Program[0], path); err != nil {
		t.Fatal(err)
	}
	equal(t, git.Plugins().Find(cases.Program[1]), path)
	watch := watchPath(path)
	for _, row := range cases.Replacements {
		if row[0] == nil {
			err = os.Remove(path)
		} else {
			err = WriteAtomic(path, []byte(row[0].(string)))
		}
		if err != nil {
			t.Fatal(err)
		}
		equal(t, watch.Changed(), row[1])
	}
}
