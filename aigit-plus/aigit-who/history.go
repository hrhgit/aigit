// aigit-who 按路径查询宿主观察到的写入，版本和工具各自提供事实。
package main

import (
	"bufio"
	"bytes"
	"cmp"
	"encoding/json/v2"
	"errors"
	"fmt"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
)

type record struct {
	Session  string   `json:"session"`
	Actor    *string  `json:"actor" kit:"nullable"`
	Tool     string   `json:"tool"`
	Call     *string  `json:"call" kit:"nullable"`
	Paths    []string `json:"paths"`
	Reported bool     `json:"reported"`
	Failed   bool     `json:"failed"`
	Before   string   `json:"before"`
	After    string   `json:"after"`
}
type change struct {
	Seq  uint64 `json:"seq"`
	At   int64  `json:"at"`
	Dir  string `json:"dir"`
	Data record `json:"data"`
}
type row = map[string]any

func shard(path string) string { return fmt.Sprintf("%02x.jsonl", byte(kit.FNV1a64(path))) }

// 两次 ls-tree 各读所有相关路径，删除后的对象和模式留空。
func objects(dir, rev string, paths []string) (map[string][2]string, error) {
	args := append([]string{"--literal-pathspecs", "ls-tree", "-z", rev, "--"}, paths...)
	raw, err := kit.Command(dir, "git", args...).Output()
	if err != nil {
		return nil, err
	}
	result := map[string][2]string{}
	for line := range strings.SplitSeq(string(raw), "\x00") {
		if line == "" {
			continue
		}
		header, path, _ := strings.Cut(line, "\t")
		parts := strings.Fields(header)
		if len(parts) != 3 {
			return nil, kit.Errorf("git", "无法读取 %s 的文件信息", rev)
		}
		if parts[1] != "tree" {
			result[path] = [2]string{parts[2], parts[0]}
		}
	}
	return result, nil
}

func index(root string, e change) error {
	r := e.Data
	source := "tool_report"
	if !r.Reported {
		source = "version_diff"
		out, err := kit.Command(e.Dir, "git", "diff", "--name-only", "--no-renames", "-z", r.Before, r.After, "--").Output()
		if err != nil {
			return err
		}
		r.Paths = strings.Split(strings.TrimSuffix(string(out), "\x00"), "\x00")
	}
	if len(r.Paths) == 0 || r.Paths[0] == "" {
		return nil
	}
	after, err := objects(e.Dir, r.After, r.Paths)
	if err != nil {
		return err
	}
	before := after
	if r.Before != r.After {
		before, err = objects(e.Dir, r.Before, r.Paths)
		if err != nil {
			return err
		}
	}
	host, session, _ := strings.Cut(r.Session, "/")
	dir := filepath.Join(root, fmt.Sprintf("%016x", kit.FNV1a64(e.Dir)))
	if err := os.MkdirAll(dir, 0700); err != nil {
		return err
	}
	batches := map[string][]row{}
	slices.Sort(r.Paths)
	for _, p := range slices.Compact(r.Paths) {
		if before[p] == after[p] && (!r.Reported || r.Failed) {
			continue
		}
		item := row{"seq": e.Seq, "at": e.At, "workdir": e.Dir, "host": host, "session": session, "actor": r.Actor, "tool": r.Tool, "tool_id": r.Call, "path_source": source, "path": p, "before_version": r.Before, "after_version": r.After}
		for key, obj := range map[string][2]string{"before": before[p], "after": after[p]} {
			item[key+"_object"], item[key+"_mode"] = nil, nil
			if obj[0] != "" {
				item[key+"_object"], item[key+"_mode"] = obj[0], obj[1]
			}
		}
		file := filepath.Join(dir, shard(p))
		batches[file] = append(batches[file], item)
	}
	for file, items := range batches {
		if err := appendBatch(file, items); err != nil {
			return err
		}
	}
	return nil
}

// 只在首次查询和追赶新事件时写。游标在整批写完后推进，重放同一事件时按序号和路径去重。
func appendBatch(file string, items []row) error {
	f, err := os.OpenFile(file, os.O_CREATE|os.O_RDWR|os.O_APPEND, 0600)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	end, err := f.Seek(0, io.SeekEnd)
	if err != nil {
		return err
	}
	var buf bytes.Buffer
	if end > 0 {
		var last [1]byte
		if _, err = f.ReadAt(last[:], end-1); err != nil {
			return err
		}
		if last[0] != '\n' {
			buf.WriteByte('\n')
		}
	}
	for _, item := range items {
		data, err := json.Marshal(item, json.Deterministic(true))
		if err != nil {
			return err
		}
		buf.Write(data)
		buf.WriteByte('\n')
	}
	_, err = f.Write(buf.Bytes())
	return err
}

func lookup(root, path string) ([]row, error) {
	dirs, err := os.ReadDir(root)
	if err != nil && !os.IsNotExist(err) {
		return nil, err
	}
	result := []row{}
	seen := map[float64]bool{}
	for _, dir := range dirs {
		if !dir.IsDir() {
			if strings.HasSuffix(dir.Name(), ".jsonl") {
				return nil, kit.Errorf("format", "不支持未分组的记录 %s", filepath.Join(root, dir.Name()))
			}
			continue
		}
		f, err := os.Open(filepath.Join(root, dir.Name(), shard(path)))
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			return nil, err
		}
		in := bufio.NewReader(f)
		for {
			line, err := in.ReadBytes('\n')
			if errors.Is(err, io.EOF) {
				break
			}
			if err != nil {
				_ = f.Close()
				return nil, err
			}
			var item row
			if kit.Decode(line, &item) != nil || item["path"] != path {
				continue
			}
			if seq, ok := item["seq"].(float64); ok {
				if seen[seq] {
					continue
				}
				seen[seq] = true
			}
			result = append(result, item)
		}
		if err := f.Close(); err != nil {
			return nil, err
		}
	}
	slices.SortStableFunc(result, func(a, b row) int { x, _ := a["at"].(float64); y, _ := b["at"].(float64); return cmp.Compare(x, y) })
	return result, nil
}

func refresh(g *kit.Git, root string) error {
	// 同时查两个文件时只由先拿到锁的一方追赶，防止后到的旧游标覆盖新进度。
	lock, err := kit.Lock(root + ".lock")
	if err != nil {
		return err
	}
	defer lock.Unlock()
	cursor := root + ".seq"
	since := "0"
	if data, err := os.ReadFile(cursor); err == nil {
		since = string(data)
	} else if !os.IsNotExist(err) {
		return err
	}
	for {
		var reply struct {
			Events []change `json:"events"`
		}
		if err := kit.Aigit(g.WorkTree, &reply, "agent", "events", "--since", since, "--match", `{"type":"autoland.recorded"}`, "--last", "256", "--json"); err != nil {
			return err
		}
		for _, e := range reply.Events {
			if err := index(root, e); err != nil {
				return err
			}
			since = strconv.FormatUint(e.Seq, 10)
			if err := kit.WriteFileAtomic(cursor, []byte(since), false); err != nil {
				return err
			}
		}
		if len(reply.Events) < 256 {
			return nil
		}
	}
}
