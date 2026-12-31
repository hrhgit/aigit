package kit

import (
	"bytes"
	"strings"
)

// DiffNamesBatch 传入一批 [版本, 基线]，按原顺序返回文件名。基线为空时和第一父提交比，根提交和空树比。
func (g *Git) DiffNamesBatch(versions [][2]string) ([][]string, error) {
	if len(versions) == 0 {
		return nil, nil
	}
	var input bytes.Buffer
	for _, v := range versions {
		input.WriteString(v[0])
		if v[1] != "" {
			input.WriteString(" " + v[1])
		}
		input.WriteByte('\n')
	}
	data, err := g.Run(input.Bytes(), "diff-tree", "--stdin", "--root", "--diff-merges=first-parent", "--always", "--format=%x00%H", "--name-only", "--no-ext-diff", "--no-relative", "--no-renames", "-r", "-z")
	if err != nil {
		return nil, err
	}
	records := strings.Split(strings.TrimLeft(strings.ToValidUTF8(string(data), "�"), "\x00"), "\x00\x00")
	names := make([][]string, len(versions))
	for i, v := range versions {
		if i >= len(records) {
			return nil, Errorf("git", "版本 %s 的文件差异缺失或顺序错误", v[0])
		}
		fields := strings.Split(strings.TrimSuffix(records[i], "\x00"), "\x00")
		if fields[0] != v[0] {
			return nil, Errorf("git", "版本 %s 的文件差异缺失或顺序错误", v[0])
		}
		names[i] = fields[1:]
		if len(names[i]) > 0 {
			names[i][0] = strings.TrimPrefix(names[i][0], "\n")
		}
	}
	return names, nil
}
