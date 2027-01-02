package main

import (
	"cmp"
	"encoding/json/v2"
	"io"
	"os"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// run 只写独立的回执。目录状态始终只由处理底座事件的进程写。
type runNotice struct {
	When      string   `json:"when"`
	ID        string   `json:"id"`
	Directory string   `json:"directory"`
	Agent     *string  `json:"agent"`
	Nested    bool     `json:"nested"`
	Requested []string `json:"requested"`
	Command   []string `json:"command"`
	ExitCode  *int     `json:"exit_code" kit:"nullable"`
}

func beforeRun(app *kit.App, in io.Reader) error {
	data, err := io.ReadAll(in)
	if err != nil {
		return err
	}
	var n runNotice
	if err := kit.Decode(data, &n); err != nil {
		return err
	}
	if n.When == "queued" {
		app.Say(map[string]any{"ok": true, "do": "run", "note": nil}, "")
		return nil
	}
	if n.Nested || value(n.Agent) == "" || n.ID == "" {
		return nil
	}
	g, err := kit.DiscoverLocal(n.Directory)
	if err != nil {
		return err
	}
	path := statePath(g.CommonDir, g.WorkTree)
	data, err = os.ReadFile(path)
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		return err
	}
	st, err := decodeState(path, data)
	if err != nil {
		return err
	}
	if st.At != g.WorkTree {
		return nil
	}
	return n.record(path, st.Open)
}

func runDir(path, ticket string) string { return path + ".run-" + digest(ticket) }

type runResult struct {
	ID     string   `json:"id"`
	Scopes []string `json:"scopes"`
	Code   *int     `json:"code" kit:"nullable"`
}

// 同一会话同时跑两条相同命令时无法辨认是哪次工具。一次工具对应
// 多次执行时也不能从中挑一次算通过。两种情况都让会话单独重跑。
func (n runNotice) record(path string, open map[string]job) error {
	asked := digest(strings.Join(n.Requested, "\x00"))
	var ticket string
	for _, j := range open {
		if j.Run == "" || cmp.Or(j.Worker, j.Session) != value(n.Agent) || j.Receipt.Asked != asked {
			continue
		}
		if ticket != "" {
			return nil
		}
		ticket = j.Run
	}
	if ticket == "" {
		return nil
	}
	dir := runDir(path, ticket)
	file := filepath.Join(dir, digest(n.ID))
	var result runResult
	switch n.When {
	case "starting":
		if err := os.MkdirAll(dir, 0700); err != nil {
			return err
		}
		scopes, proven := scopeOf([][]string{n.Command}, checkPrefixes(n.Directory))
		if !proven {
			scopes = nil
		}
		result = runResult{ID: n.ID, Scopes: scopes}
	case "finished":
		if !readReceipt(file, &result) || result.ID != n.ID || result.Code != nil {
			return nil
		}
		result.Code = n.ExitCode
	default:
		return nil
	}
	data, err := json.Marshal(result)
	if err != nil {
		return err
	}
	return kit.WriteFileAtomic(file, data, false)
}

func (w *work) runResult(ticket string) (runResult, bool) {
	dir := runDir(w.path, ticket)
	files, err := os.ReadDir(dir)
	if err != nil || len(files) != 1 {
		return runResult{}, false
	}
	var result runResult
	name := files[0].Name()
	if !readReceipt(filepath.Join(dir, name), &result) || digest(result.ID) != name || result.Code == nil || len(result.Scopes) == 0 {
		return runResult{}, false
	}
	return result, true
}

func (w *work) checkResult(j job, base string, ok *bool) {
	if j.Receipt.Local {
		if !j.Receipt.Ambiguous {
			w.localResult(j.Receipt, base, ok)
		}
		return
	}
	if len(j.Checks) == 0 {
		return
	}
	if j.Run != "" {
		if result, complete := w.runResult(j.Run); complete {
			w.checked(result.Scopes, *result.Code == 0)
			return
		}
	}
	// 跳过、缩小范围和跨目录都可能报成功。只有本次、本目录的回执能解除阻挡。
	if (j.Receipt.Queued || j.Run != "") && ok != nil && *ok {
		ok = nil
	}
	if ok != nil {
		if *ok || j.Proven {
			w.checked(j.Checks, *ok)
		}
	} else if j.Proven {
		for _, scope := range j.Checks {
			if !w.Failed[scope] {
				w.Failed[scope] = false
			}
		}
		if !w.Commit {
			w.Due = ""
		}
	}
}
