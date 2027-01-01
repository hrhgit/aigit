package kit

import (
	"fmt"
	"strconv"
	"strings"
)

// WorktreeHold 的同一把键用来登记、续期和放开。何时续、是否随 publish
// 一起放开由使用目录的插件决定。
type WorktreeHold struct {
	Dir, Key string
}

// HoldEntry 的 Until 是到期的 Unix 秒数。跟进程走的占位没有到期时间。
type HoldEntry struct {
	Key   string `json:"key"`
	Until *int64 `json:"until"`
}

type holdList struct {
	Holds []HoldEntry `json:"holds"`
}

// For 从这次登记起再占 seconds 秒。
func (h WorktreeHold) For(seconds int) error {
	return Aigit(h.Dir, &holdList{}, "hold", h.Key, "--for", strconv.Itoa(seconds), "--json")
}

func (h WorktreeHold) Release() error {
	return Aigit(h.Dir, &struct{}{}, "hold", "--release", h.Key, "--json")
}

func Holds(dir string) ([]HoldEntry, error) {
	var list holdList
	if err := Aigit(dir, &list, "hold", "--list", "--json"); err != nil {
		return nil, err
	}
	return list.Holds, nil
}

// ReleaseOnPublish 把交还目录的选项放进同一条 publish 命令，避免放开之后、
// 记下版本之前又有改动并进来。交还其他目录时可单独放开而不跟进主干。
func ReleaseOnPublish(args, keys []string, catchUp bool) []string {
	for _, key := range keys {
		args = append(args, "--release-hold", key)
	}
	if catchUp {
		args = append(args, "--catch-up")
	}
	return args
}

const RunHoldPrefix = "aigit-run-"

// RunHold 用每次执行独有的工作路径生成键，供其他插件识别。
func RunHold(dir, scratch string) WorktreeHold {
	return WorktreeHold{Dir: dir, Key: fmt.Sprintf("%s%016x", RunHoldPrefix, FNV1a64(scratch))}
}

// HashedHoldKey 只认带完整 16 位十六进制编号的键。
func HashedHoldKey(key, prefix string) bool {
	id, ok := strings.CutPrefix(key, prefix)
	return ok && len(id) == 16 && strings.Trim(id, "0123456789abcdefABCDEF") == ""
}
