package match

import (
	"regexp"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// pathRule 是一条 .gitignore 写法的路径。
type pathRule struct{ re *regexp.Regexp }

func (r pathRule) hits(path string) bool { return r.re.MatchString(path) }

// newPathRule 按 .gitignore 的规则：中间或开头有斜杠就从根算起，没有就在哪一层都行，
// 对上一个目录就包括它里面的全部。
func newPathRule(pattern string) (pathRule, error) {
	p := strings.TrimSuffix(pattern, "/")
	if p == "" || strings.HasPrefix(p, "!") {
		return pathRule{}, kit.Errorf("match", "路径 %q 不能用", pattern)
	}
	rooted := strings.Contains(p, "/")
	p = strings.TrimPrefix(p, "/")
	var b strings.Builder
	b.WriteString("^")
	if !rooted {
		b.WriteString("(?:.*/)?")
	}
	for i := 0; i < len(p); i++ {
		rest := p[i:]
		switch {
		case strings.HasPrefix(rest, "**/"):
			b.WriteString("(?:.*/)?")
			i += 2
		case strings.HasPrefix(rest, "**"):
			b.WriteString(".*")
			i++
		case p[i] == '*':
			b.WriteString("[^/]*")
		case p[i] == '?':
			b.WriteString("[^/]")
		case p[i] == '[' && strings.Contains(rest, "]"):
			set := rest[:strings.Index(rest, "]")+1]
			b.WriteString(strings.Replace(set, "[!", "[^", 1))
			i += len(set) - 1
		case p[i] == '\\' && i+1 < len(p):
			i++
			b.WriteString(regexp.QuoteMeta(p[i : i+1]))
		default:
			b.WriteString(regexp.QuoteMeta(p[i : i+1]))
		}
	}
	b.WriteString("(?:/.*)?$")
	re, err := regexp.Compile(b.String())
	if err != nil {
		return pathRule{}, kit.Errorf("match", "路径 %q 不能用：%v", pattern, err)
	}
	return pathRule{re}, nil
}
