package main

import (
	"os"
	"path/filepath"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 命令返回成功不代表跑了原来要求的范围。只接受工具执行期间留下的回执。
type receipt struct {
	Path      string `json:"path"`
	Before    string `json:"before"`
	Asked     string `json:"asked"`
	Queued    bool   `json:"queued,omitempty" kit:"default"`
	Local     bool   `json:"local"`
	Ambiguous bool   `json:"ambiguous"`
}

func readReceipt(path string, dest any) bool {
	data, err := os.ReadFile(path)
	return err == nil && kit.Decode(data, dest) == nil
}
func (w *work) localReceipt(key string) receipt {
	g, err := kit.DiscoverLocal(w.Dir)
	if err != nil {
		return receipt{Local: true, Ambiguous: true}
	}
	r := receipt{Path: filepath.Join(g.GitDir, "aigit-test-local.json"), Local: true}
	var prev struct {
		ID string `json:"run_id"`
	}
	if readReceipt(r.Path, &prev) {
		r.Before = prev.ID
	}
	for k, j := range w.Open {
		if k != key && j.Receipt.Path == r.Path {
			r.Ambiguous = true
			j.Receipt.Ambiguous = true
			w.Open[k] = j
		}
	}
	return r
}
func (w *work) localResult(r receipt, base string, ok *bool) {
	var report struct {
		ID       string `json:"run_id"`
		Plan     bool   `json:"plan"`
		Executed bool   `json:"executed"`
		Workdir  string `json:"workdir"`
		Base     string `json:"base"`
		Passed   bool   `json:"passed"`
		Units    []struct {
			Block  string `json:"block"`
			Cmd    string `json:"cmd"`
			Passed bool   `json:"passed"`
		} `json:"units"`
	}
	if !readReceipt(r.Path, &report) || report.ID == "" || report.ID == r.Before || report.Plan || !report.Executed || report.Base != base || filepath.Clean(report.Workdir) != w.Dir || ok != nil && report.Passed != *ok {
		return
	}
	passed := report.Passed
	var scopes, cleared []string
	for _, unit := range report.Units {
		key := "local " + digest(unit.Block+"\x00"+unit.Cmd)
		if unit.Passed == passed {
			scopes = append(scopes, key)
		} else {
			cleared = append(cleared, key)
		}
	}
	if len(scopes) == 0 || passed && len(cleared) > 0 {
		return
	}
	for _, key := range cleared {
		delete(w.Failed, key)
	}
	w.checked(scopes, passed)
}
