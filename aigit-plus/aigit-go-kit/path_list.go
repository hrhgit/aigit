package kit

import (
	"fmt"
	"strings"
)

// PathList 在提示里列出路径。省略后面的路径时，在总数后加上 noun。
func PathList(paths []string, noun string) string {
	const most = 8
	text := strings.Join(paths[:min(len(paths), most)], "、")
	if len(paths) > most {
		text += fmt.Sprintf(" 等 %d 个%s", len(paths), noun)
	}
	return text
}
