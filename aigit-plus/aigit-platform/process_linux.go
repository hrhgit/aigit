package main

import (
	"errors"
	"os"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"unicode/utf8"
)

func isWSL() bool {
	version, err := os.ReadFile("/proc/version")
	return err == nil && wslVersion(string(version))
}

func wslVersion(version string) bool { return strings.Contains(strings.ToLower(version), "microsoft") }

func bootTime(stat string) (int64, error) {
	for line := range strings.SplitSeq(stat, "\n") {
		if value, ok := strings.CutPrefix(line, "btime "); ok {
			return strconv.ParseInt(strings.TrimSpace(value), 10, 64)
		}
	}
	return 0, unavailable
}

func boot() (int64, error) {
	stat, err := os.ReadFile("/proc/stat")
	if err != nil {
		return 0, err
	}
	return bootTime(string(stat))
}

func probe() error {
	if _, err := boot(); err != nil {
		return err
	}
	dir, err := os.Open("/proc")
	if err != nil {
		return err
	}
	return dir.Close()
}

// /proc/<pid>/stat 的进程名可以含空格和右括号，最后一个右括号之后才是状态。
func procStat(text string) (string, uint32, int64, error) {
	end := strings.LastIndexByte(text, ')')
	fields := strings.Fields(text[end+1:])
	if end < 0 || len(fields) < 20 {
		return "", 0, 0, unavailable
	}
	parent, err := strconv.ParseUint(fields[1], 10, 32)
	if err != nil {
		return "", 0, 0, err
	}
	ticks, err := strconv.ParseInt(fields[19], 10, 64)
	return fields[0], uint32(parent), ticks, err
}

func deleted(path string) string {
	if clean := strings.TrimSuffix(path, " (deleted)"); clean != "" {
		return clean
	}
	return path
}

func mappedFile(line string) string {
	for range 5 {
		line = strings.TrimLeft(line, " \t")
		end := strings.IndexAny(line, " \t")
		if end < 0 {
			return ""
		}
		line = line[end:]
	}
	path := strings.TrimLeft(line, " \t")
	if !strings.HasPrefix(path, "/") {
		return ""
	}
	return deleted(path)
}

func gone(err error) bool { return os.IsNotExist(err) || errors.Is(err, syscall.ESRCH) }

func link(path string) (*string, error) {
	value, err := os.Readlink(path)
	if gone(err) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	value = deleted(value)
	return &value, nil
}

func readProcess(base string, pid uint32, boot int64) (process, error) {
	var p process
	data, err := os.ReadFile(base + "/stat")
	if err != nil {
		return p, err
	}
	state, parent, ticks, err := procStat(string(data))
	if err != nil {
		return p, err
	}
	if state == "Z" || state == "X" {
		return p, syscall.ESRCH
	}
	// Linux 的 /proc/<pid>/stat 用 USER_HZ，当前发行目标的单位都是每秒 100 个时钟滴答。
	p.PID, p.PPID, p.Start = pid, parent, boot+ticks/100
	p.Exe, err = link(base + "/exe")
	if err != nil {
		return p, err
	}
	p.Cwd, err = link(base + "/cwd")
	if err != nil {
		return p, err
	}
	fds, err := os.ReadDir(base + "/fd")
	if err != nil {
		return p, err
	}
	for _, fd := range fds {
		target, err := link(base + "/fd/" + fd.Name())
		if err != nil {
			return p, err
		}
		if target != nil && strings.HasPrefix(*target, "/") {
			p.Files = append(p.Files, *target)
		}
	}
	maps, err := os.ReadFile(base + "/maps")
	if err != nil {
		return p, err
	}
	if !utf8.Valid(maps) {
		return p, unavailable
	}
	for line := range strings.SplitSeq(string(maps), "\n") {
		if path := mappedFile(line); path != "" {
			p.Files = append(p.Files, path)
		}
	}
	slices.Sort(p.Files)
	p.Files = slices.Compact(p.Files)
	return p, nil
}

func snapshot(uid uint32) (processTable, error) {
	var table processTable
	started, err := boot()
	if err != nil {
		return table, err
	}
	dir, err := os.Open("/proc")
	if err != nil {
		return table, err
	}
	defer func() { _ = dir.Close() }()
	names, err := dir.Readdirnames(-1)
	if err != nil {
		return table, err
	}
	for _, name := range names {
		pid, err := strconv.ParseUint(name, 10, 32)
		if err != nil {
			continue
		}
		base := "/proc/" + name
		var info syscall.Stat_t
		err = syscall.Stat(base, &info)
		if err == nil && info.Uid != uid {
			continue
		}
		var p process
		if err == nil {
			p, err = readProcess(base, uint32(pid), started)
		}
		if gone(err) {
			continue
		}
		if err != nil {
			table.Skipped++
			continue
		}
		table.Procs = append(table.Procs, p)
	}
	return table, nil
}
