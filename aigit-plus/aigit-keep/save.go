package main

import (
	"fmt"
	"strings"
	"sync"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type saveOutcome struct {
	dir      string
	repo     history
	conflict *conflict
	err      error
}

func saveAll(g *kit.Git, dirs []string, currentOnly, turnEnd bool, result map[string]any) (map[string]any, string, error) {
	outcomes := make([]saveOutcome, 0, len(dirs))
	saved := 0
	for _, dir := range dirs {
		repo, err := openHistory(g, dir)
		if err == nil && currentOnly && repo.root != g.WorkTree {
			continue
		}
		if err == nil {
			var changed bool
			changed, err = repo.save()
			if changed && err == nil {
				saved++
			}
		}
		outcomes = append(outcomes, saveOutcome{dir: dir, repo: repo, err: err})
	}

	// 所有本机版本都已处理。各库独立推拉，按声明顺序汇总，避免慢库挡住其他库。
	deadline := time.Now().Add(networkBudget)
	var group sync.WaitGroup
	for i := range outcomes {
		item := &outcomes[i]
		if item.err == nil {
			group.Go(func() {
				item.conflict, item.err = item.repo.sync(deadline)
			})
		}
	}
	group.Wait()

	conflicts := []conflict{}
	failures := []map[string]string{}
	var messages []string
	for _, item := range outcomes {
		if item.conflict != nil {
			conflicts = append(conflicts, *item.conflict)
		}
		if item.err != nil {
			e := kit.AsError(item.err)
			failures = append(failures, map[string]string{"dir": item.dir, "error": e.Code, "message": e.Message})
			messages = append(messages, item.dir+" "+e.Message)
		}
	}
	result["saved"], result["conflicts"], result["errors"] = saved, conflicts, failures
	message := conflictMessage(conflicts)
	if len(failures) > 0 {
		result["ok"], result["error"], result["data"] = false, failures[0]["error"], nil
		summary := strings.Join(messages, "\n")
		result["message"] = summary
		message += "\n" + summary
	}
	if turnEnd {
		if message != "" {
			result["text"] = message
		}
		return result, message, nil
	}
	return result, fmt.Sprintf("保存了 %d 个目录", saved) + message, nil
}
