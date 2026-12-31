package match

import (
	"slices"
	"strings"

	"mvdan.cc/sh/v3/syntax"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
)

// Wrap 是包在命令外面的几个词，例如 aigit test exec --。由提供它的插件登记。
type Wrap []string

// maxShell 再长的命令不拆，免得拖慢一次工具调用。
const maxShell = 64 << 10

// Split 把一行 shell 拆成各条命令，去掉前面的环境变量和包装。拆不开时是 nil。
// 管道、&&、子 shell 和 $() 里的都算。词里有变量的照原样留着，不展开。
func Split(line string, wraps []Wrap) event.Commands {
	if len(line) > maxShell {
		return nil
	}
	file, err := syntax.NewParser(syntax.Variant(syntax.LangBash)).Parse(strings.NewReader(line), "")
	if err != nil {
		return nil
	}
	commands := event.Commands{}
	printer := syntax.NewPrinter()
	syntax.Walk(file, func(node syntax.Node) bool {
		call, ok := node.(*syntax.CallExpr)
		if !ok || len(call.Args) == 0 {
			return true
		}
		var words []string
		for _, arg := range call.Args {
			words = append(words, literal(arg, printer))
		}
		if words = unwrap(words, wraps); len(words) > 0 {
			commands = append(commands, words)
		}
		return true
	})
	return commands
}

// literal 去掉引号。有变量或替换的部分照原样写出来。
func literal(word *syntax.Word, printer *syntax.Printer) string {
	var b strings.Builder
	var add func(parts []syntax.WordPart)
	add = func(parts []syntax.WordPart) {
		for _, part := range parts {
			switch p := part.(type) {
			case *syntax.Lit:
				b.WriteString(unescape(p.Value))
			case *syntax.SglQuoted:
				b.WriteString(p.Value)
			case *syntax.DblQuoted:
				add(p.Parts)
			default:
				_ = printer.Print(&b, part)
			}
		}
	}
	add(word.Parts)
	return b.String()
}

func unescape(text string) string {
	var b strings.Builder
	for i := 0; i < len(text); i++ {
		if text[i] == '\\' && i+1 < len(text) {
			if i++; text[i] == '\n' {
				continue
			}
		}
		b.WriteByte(text[i])
	}
	return b.String()
}

// plain 是到处都有、只换个方式运行后面命令的几个词。
var plain = []string{"command", "exec", "nohup", "time", "env"}

func unwrap(words []string, wraps []Wrap) []string {
	for len(words) > 0 {
		i := slices.IndexFunc(wraps, func(w Wrap) bool {
			return len(words) > len(w) && slices.Equal(words[:len(w)], w)
		})
		switch {
		case i >= 0:
			words = words[len(wraps[i]):]
		case slices.Contains(plain, words[0]) && len(words) > 1 && !strings.HasPrefix(words[1], "-"):
			words = words[1:]
			for len(words) > 1 && assigns(words[0]) {
				words = words[1:]
			}
		default:
			return words
		}
	}
	return words
}

func assigns(word string) bool {
	name, _, ok := strings.Cut(word, "=")
	return ok && syntax.ValidName(name)
}
