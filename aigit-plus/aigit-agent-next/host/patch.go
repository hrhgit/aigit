package host

import (
	"fmt"
	"path/filepath"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
)

// PatchTool 翻译 Codex 和 dsh 共用的补丁格式。移动时原名和新名都算一次写。
func PatchTool(t event.Tool, cwd, patch string) event.Tool {
	var paths event.Paths
	seen := make(map[string]bool)
	overwrite := false
	for line := range strings.Lines(patch) {
		op, file, ok := patchHeader(line)
		if !ok {
			continue
		}
		if file == "" {
			return t
		}
		if !filepath.IsAbs(file) {
			file = filepath.Join(cwd, file)
		}
		if !seen[file] {
			paths = append(paths, file)
			seen[file] = true
		}
		overwrite = overwrite || op == "*** Add File: "
	}
	if len(paths) > 0 {
		t.Kind, t.Writes = []string{event.KindWrite}, &paths
		if overwrite {
			t.Kind = append(t.Kind, event.KindOverwrite)
		}
	}
	return t
}

func patchHeader(line string) (string, string, bool) {
	for _, prefix := range []string{"*** Add File: ", "*** Update File: ", "*** Delete File: ", "*** Move to: "} {
		if file, ok := strings.CutPrefix(line, prefix); ok {
			return prefix, strings.TrimSpace(file), true
		}
	}
	return "", "", false
}

// ScrubPatch 只保留补丁的结构，同一路径在一份补丁里仍然相同。
func ScrubPatch(patch string) string {
	names := map[string]string{}
	lines := strings.Split(patch, "\n")
	for i, line := range lines {
		if prefix, file, ok := patchHeader(line); ok {
			if _, seen := names[file]; !seen {
				names[file] = fmt.Sprintf("file%d", len(names)+1)
			}
			lines[i] = prefix + names[file]
			continue
		}
		switch line {
		case "*** Begin Patch", "*** End Patch", "*** End of File", "":
		default:
			if strings.HasPrefix(line, "@@") {
				lines[i] = "@@"
			} else if strings.ContainsAny(line[:1], "+- ") {
				lines[i] = line[:1] + "x"
			} else {
				lines[i] = "x"
			}
		}
	}
	return strings.Join(lines, "\n")
}
