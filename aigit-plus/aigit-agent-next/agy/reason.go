package agy

import (
	"bytes"
	"math"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
)

// CLI 的错误记录使用本地时间，不带年份。只有会话所在的日志、执行器的
// RESOURCE_EXHAUSTED 429 和具体等待时长齐全，才能给出重置时间。
var quotaCode = regexp.MustCompile(`^E([0-9]{4} [0-9:]{8})\.[0-9]+\s+[0-9]+ errorreport\.go:[0-9]+\] agent executor error:.*RESOURCE_EXHAUSTED \(code 429\).*?Resets in ([0-9]+[0-9.hms]*[hms])\b`)
var conversation = regexp.MustCompile(`\b[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}\b`)

func (Host) Reason(t host.Target, s host.Selector) host.Stop {
	if s.Start == 0 || t.Session == "" || conversation.FindString(t.Session) != t.Session {
		return host.Stop{}
	}
	root := t.Address["app"]
	if root == "" {
		root = host.Home("", ".gemini/antigravity-cli")
	}
	logs, _ := filepath.Glob(filepath.Join(root, "log", "cli-*.log"))
	for _, path := range slices.Backward(logs) {
		info, err := os.Stat(path)
		if err != nil || info.ModTime().Unix() < s.Start {
			continue
		}
		var reset int64
		var belongs bool
		err = host.Backwards(path, func(line []byte) bool {
			if reset == 0 {
				reset = resetTime(line, s)
			}
			if reset != 0 {
				// 同一份日志可能跨会话，只看报错前最近一次会话标记。
				if id := conversation.Find(line); id != nil && (bytes.Contains(line, []byte("conversation")) || bytes.Contains(line, []byte(t.Session))) {
					belongs = bytes.Equal(id, []byte(t.Session))
					return false
				}
			}
			return true
		})
		if err == nil && belongs && reset != 0 {
			return host.Stop{Reason: "quota", ResetAt: &reset}
		}
	}
	return host.Stop{}
}

func resetTime(line []byte, s host.Selector) int64 {
	fields := quotaCode.FindSubmatch(line)
	if fields == nil {
		return 0
	}
	delay, err := time.ParseDuration(string(fields[2]))
	if err != nil || delay <= 0 {
		return 0
	}
	near := time.Unix(s.Start, 0)
	stamp, err := time.ParseInLocation("0102 15:04:05", string(fields[1]), near.Location())
	if err != nil {
		return 0
	}
	at := stamp.AddDate(near.Year(), 0, 0)
	if at.Month() == 1 && near.Month() == 12 {
		at = at.AddDate(1, 0, 0)
	}
	if at.Unix() < s.Start || s.End > 0 && at.Unix() > s.End {
		return 0
	}
	return at.Unix() + int64(math.Ceil(delay.Seconds()))
}
