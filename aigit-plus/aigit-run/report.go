package main

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type report struct {
	OK     bool      `json:"ok"`
	Jobs   []*job    `json:"jobs"`
	Recent *[]sample `json:"recent,omitzero"`
}

func look(recent *uint) (*report, error) {
	home := stateDir()
	if home == "" {
		return nil, kit.Errorf("home", "找不到用户目录")
	}
	r := &report{OK: true, Jobs: []*job{}}
	if _, err := os.Stat(filepath.Join(home, "jobs")); err == nil {
		lock, err := kit.Lock(filepath.Join(home, "jobs.lock"))
		if err != nil {
			return nil, err
		}
		jobs, err := liveJobs(home)
		lock.Unlock()
		if err != nil {
			return nil, err
		}
		r.Jobs = append(r.Jobs, jobs...)
	} else if !errors.Is(err, fs.ErrNotExist) {
		return nil, err
	}
	now := kit.NowMS()
	for _, j := range r.Jobs {
		if j.WaitingSince != nil {
			j.WaitMS += now - min(now, *j.WaitingSince)
			j.WaitingSince = nil
		}
	}
	if recent != nil {
		samples, err := latest(home, *recent)
		if err != nil {
			return nil, err
		}
		r.Recent = &samples
	}
	return r, nil
}

func (r *report) text() string {
	var lines []string
	if len(r.Jobs) == 0 {
		lines = append(lines, "没有正在跑或排队的命令")
	}
	for _, j := range r.Jobs {
		state := "等候"
		if j.State == runningState {
			state = "运行"
		}
		lines = append(lines,
			fmt.Sprintf("%s  %d  %s  %s", state, j.PID, j.Source, j.Directory),
			fmt.Sprintf("  %s  %s", j.CommandKey[:8], details(j.Agent, j.SubmittedAtMS, j.WaitMS, j.EstimatedMS)))
		if j.Command != nil {
			lines = append(lines, fmt.Sprintf("  %d  %s", j.Command.PID, j.Command.Command))
		} else {
			lines = append(lines, "  "+j.Requested)
		}
	}
	if r.Recent != nil {
		lines = append(lines, fmt.Sprintf("最近结束的 %d 次", len(*r.Recent)))
		for _, s := range *r.Recent {
			ran := "没有完整跑完"
			if s.RunMS != nil {
				ran = "执行 " + duration(*s.RunMS)
			}
			lines = append(lines, fmt.Sprintf("%s %s  %s  %s  总计 %s", s.Program, s.CommandKey[:8],
				details(s.Agent, s.SubmittedAtMS, s.WaitMS, s.EstimatedMS), ran, duration(s.FinishedAtMS-min(s.FinishedAtMS, s.SubmittedAtMS))))
		}
	}
	return strings.Join(lines, "\n")
}

func details(agent *string, submitted, wait uint64, estimated *uint64) string {
	var parts []string
	if agent != nil {
		parts = append(parts, *agent)
	}
	parts = append(parts, time.UnixMilli(int64(submitted)).UTC().Format("15:04:05 UTC 提交"), "排队 "+duration(wait))
	if estimated != nil {
		parts = append(parts, "预计执行 "+duration(*estimated))
	}
	return strings.Join(parts, "  ")
}

func duration(ms uint64) string {
	if ms < 1000 {
		return fmt.Sprintf("%d 毫秒", ms)
	}
	return fmt.Sprintf("%.1f 秒", float64(ms)/1000)
}
