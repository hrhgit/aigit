package main

import (
	"bytes"
	"cmp"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json/v2"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 历史只用来估时和显示最近几次，丢了不影响排队正确。一行一条，只往后加，太长就丢掉前一半。

const maxHistory = 1 << 20

type sample struct {
	CommandKey    string  `json:"command_key"`
	Source        string  `json:"source"`
	Program       string  `json:"program"`
	Agent         *string `json:"agent"`
	SubmittedAtMS uint64  `json:"submitted_at_ms"`
	StartedAtMS   *uint64 `json:"started_at_ms"`
	FinishedAtMS  uint64  `json:"finished_at_ms"`
	WaitMS        uint64  `json:"wait_ms"`
	RunMS         *uint64 `json:"run_ms"`       // 没完整跑完时没有
	EstimatedMS   *uint64 `json:"estimated_ms"` // 排队时用的估计
}

// historyRow 另记下算上这一次以后的估计，估时只要读最后一行。
type historyRow struct {
	sample
	NextMS *uint64 `json:"next_ms"`
}

func historyFile(home string) string { return filepath.Join(home, "history.jsonl") }

func readHistory(home string) ([]byte, error) {
	data, err := os.ReadFile(historyFile(home))
	if errors.Is(err, fs.ErrNotExist) {
		return nil, nil
	}
	return data, err
}

// lastEstimate 从后往前找这条命令最近一次完整跑完后的估计。
func lastEstimate(data []byte, key string) *uint64 {
	for {
		at := bytes.LastIndex(data, []byte(key))
		if at < 0 {
			return nil
		}
		start := bytes.LastIndexByte(data[:at], '\n') + 1
		line, _, _ := bytes.Cut(data[start:], []byte("\n"))
		var row historyRow
		if kit.Decode(line, &row) == nil && row.CommandKey == key && row.NextMS != nil {
			return row.NextMS
		}
		data = data[:start]
	}
}

func estimate(home, key string) *uint64 {
	data, err := readHistory(home)
	if err != nil {
		warn("history", "读不出以往用时，这次按未知排队：%v", err)
	}
	return lastEstimate(data, key)
}

func record(home string, s sample) error {
	lock, err := kit.Lock(filepath.Join(home, "history.lock"))
	if err != nil {
		return err
	}
	defer lock.Unlock()
	data, err := readHistory(home)
	if err != nil {
		return err
	}
	row := historyRow{sample: s}
	if s.RunMS != nil {
		// 头一次就用实际用时，之后新的占三分之二。排队时的估计可能已经旧了，这里重新读。
		next := *s.RunMS
		if last := lastEstimate(data, s.CommandKey); last != nil {
			next = (*last + 2**s.RunMS + 1) / 3
		}
		row.NextMS = &next
	}
	line, err := json.Marshal(row)
	if err != nil {
		return err
	}
	line = append(line, '\n')
	if len(data) > 0 && data[len(data)-1] != '\n' {
		line = append([]byte{'\n'}, line...) // 上一次没写完就断了
	}
	if len(data)+len(line) > maxHistory {
		half := data[len(data)/2:]
		return kit.WriteCacheAtomic(historyFile(home), append(half[bytes.IndexByte(half, '\n')+1:], line...))
	}
	file, err := os.OpenFile(historyFile(home), os.O_WRONLY|os.O_CREATE|os.O_APPEND, 0o600)
	if err != nil {
		return err
	}
	_, err = file.Write(line)
	return errors.Join(err, file.Close())
}

// latest 给出最近结束的几次，最近的在前。
func latest(home string, count uint) ([]sample, error) {
	data, err := readHistory(home)
	if err != nil {
		return nil, err
	}
	all := []sample{}
	for line := range bytes.Lines(data) {
		var row historyRow
		if kit.Decode(line, &row) == nil {
			all = append(all, row.sample)
		}
	}
	slices.Reverse(all)
	slices.SortStableFunc(all, func(a, b sample) int { return cmp.Compare(b.FinishedAtMS, a.FinishedAtMS) })
	return all[:min(uint(len(all)), count)], nil
}

// 这几个环境变量会改变同一条命令要做多少事，估时要分开。
var workloadVars = []string{"AIGIT_TEST_LONG", "AIGIT_NO_LIB", "PROPTEST_CASES", "NEXTEST_PROFILE"}

// commandKey 对同一个仓库的各个工作目录相同，别的 agent 跑过的用时可以拿来用。
func (p place) commandKey(source string, argv []string) string {
	project, relative := p.dir, ""
	if p.git != nil {
		project = p.git.CommonDir
		if rel, err := filepath.Rel(p.git.WorkTree, p.dir); err == nil && p.git.WorkTree != "" && !strings.HasPrefix(rel, "..") {
			relative = rel
		}
	}
	fields := append([]string{project, relative, source}, argv...)
	for _, name := range workloadVars {
		if value, set := os.LookupEnv(name); set {
			fields = append(fields, name, value)
		}
	}
	raw := binary.BigEndian.AppendUint64(nil, uint64(len(argv)))
	for _, field := range fields {
		raw = append(binary.BigEndian.AppendUint64(raw, uint64(len(field))), field...)
	}
	sum := sha256.Sum256(raw)
	return hex.EncodeToString(sum[:])
}
