package main

import (
	"slices"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"mvdan.cc/sh/v3/syntax"
)

const families = `cargo test,cargo check,cargo build,cargo clippy,cargo nextest,
pytest,python -m pytest,python3 -m pytest,npm test,npm run test,npm run build,npm run typecheck,npm run check,
yarn test,yarn build,pnpm test,pnpm build,bun test,go test,go build,go vet,tox,tsc,npx tsc,jest,npx jest,
vitest,npx vitest,make test,make check,mvn test,mvn verify,gradle test,./gradlew test,./gradlew build,
dotnet test,dotnet build,mypy,pyright,ctest`

// 底座的 commands 也列出管道、替换和条件里的命令。只有退出状态能证明
// 前面各项都通过的 && 链才可用来解开失败记录。
func chain(stmt *syntax.Stmt) ([][]string, bool) {
	for _, r := range stmt.Redirs {
		if r.Hdoc != nil {
			return nil, false
		}
	}
	if stmt.Background || stmt.Negated || stmt.Coprocess {
		return nil, false
	}
	switch cmd := stmt.Cmd.(type) {
	case *syntax.BinaryCmd:
		if cmd.Op != syntax.AndStmt {
			return nil, false
		}
		a, ok := chain(cmd.X)
		if !ok {
			return nil, false
		}
		b, ok := chain(cmd.Y)
		return append(a, b...), ok
	case *syntax.CallExpr:
		var words []string
		for _, arg := range cmd.Args {
			word, ok := literal(arg.Parts)
			if !ok {
				return nil, false
			}
			words = append(words, word)
		}
		return [][]string{words}, len(words) > 0
	}
	return nil, false
}

func literal(parts []syntax.WordPart) (string, bool) {
	var text strings.Builder
	for _, part := range parts {
		switch p := part.(type) {
		case *syntax.Lit:
			text.WriteString(p.Value)
		case *syntax.SglQuoted:
			text.WriteString(p.Value)
		case *syntax.DblQuoted:
			s, ok := literal(p.Parts)
			if !ok {
				return "", false
			}
			text.WriteString(s)
		default:
			return "", false
		}
	}
	return text.String(), true
}

func unwrap(words []string) (plain, queued []string) {
	for len(words) > 0 {
		switch words[0] {
		case "env", "exec", "command":
			words = words[1:]
			for len(words) > 0 && strings.Contains(words[0], "=") {
				words = words[1:]
			}
		case "aigit", "aigit-run":
			i := slices.Index(words, "--")
			if i < 0 || words[0] == "aigit" && !slices.Contains(words[:i], "run") {
				return words, queued
			}
			words = words[i+1:]
			if queued == nil {
				queued = words
			}
		default:
			return words, queued
		}
	}
	return words, queued
}

func (w *work) parseCheck(key, command string, j *job) {
	file, err := syntax.NewParser().Parse(strings.NewReader(command), "")
	if err != nil || len(file.Stmts) == 0 {
		return
	}
	var context [][]string
	for _, stmt := range file.Stmts[:len(file.Stmts)-1] {
		prev, ok := chain(stmt)
		if !ok {
			return
		}
		for _, c := range prev {
			switch c[0] {
			case "exit", "return", "exec":
				return
			case "cd", "export", "unset", "pushd", "popd":
				context = append(context, c)
			}
		}
	}
	calls, ok := chain(file.Stmts[len(file.Stmts)-1])
	calls = append(context, calls...)
	if !ok {
		return
	}
	prefixes := checkPrefixes(w.Dir)
	var asked []string
	substantive := 0
	for _, call := range calls {
		if slices.Contains([]string{"cd", "export", "unset", "pushd", "popd"}, call[0]) {
			continue
		}
		substantive++
		words, queued := unwrap(call)
		if len(calls) == 1 && (slices.Equal(words, []string{"aigit", "test", "local"}) || slices.Equal(words, []string{"aigit", "test", "local", "--json"}) || slices.Equal(words, []string{"aigit-test", "local"})) {
			j.Receipt = w.localReceipt(key)
			return
		}
		if queued != nil {
			j.Receipt.Queued, asked = true, queued
		}
	}
	if substantive == 1 && len(asked) > 0 {
		j.Receipt.Asked = digest(strings.Join(asked, "\x00"))
	}
	j.Checks, j.Proven = scopeOf(calls, prefixes)
}

func checkPrefixes(dir string) []string {
	prefixes := strings.Split(families, ",")
	if g, err := kit.DiscoverLocal(dir); err == nil {
		extra, _ := g.ConfigAll("aigit-agent.check", false)
		for _, line := range extra {
			prefixes = append(prefixes, strings.Split(line, "\n")...)
		}
	}
	return prefixes
}

func scopeOf(calls [][]string, prefixes []string) ([]string, bool) {
	var scopes []string
	proven := true
	var family string
	var location string
	for _, call := range calls {
		words, _ := unwrap(call)
		if len(words) == 0 || slices.Contains(words, "--help") || slices.Contains(words, "-h") {
			return nil, false
		}
		if slices.Contains([]string{"cd", "export", "unset", "pushd", "popd"}, words[0]) && !slices.Equal(words, []string{"cd", "."}) {
			proven = false
			location += strings.Join(words, "\x00") + "\x00"
			continue
		}
		matched := false
		for _, prefix := range prefixes {
			parts := strings.Fields(prefix)
			if len(parts) > 0 && len(words) >= len(parts) && slices.Equal(words[:len(parts)], parts) {
				kind := strings.Join(parts, " ")
				matched = true
				if family != "" && family != kind {
					proven = false
				}
				family = kind
				scopes = append(scopes, targets(kind, words[len(parts):], location)...)
				break
			}
		}
		if !matched {
			proven = false
		}
	}
	return scopes, proven
}

// 状态里只留参数摘要。多包测试拆开，后来扩大范围仍能认出覆盖了哪个包。
func targets(kind string, args []string, context string) []string {
	if strings.HasSuffix(kind, "pytest") && len(args) == 1 && (args[0] == "-q" || args[0] == "--quiet") {
		args = nil
	}
	var names []string
	if strings.HasPrefix(kind, "cargo ") {
		if context == "" && slices.Equal(args, []string{"--workspace"}) {
			return []string{kind + " --workspace"}
		}
		for len(args) > 0 {
			if (args[0] == "-p" || args[0] == "--package") && len(args) > 1 {
				names = append(names, args[1])
				args = args[2:]
			} else if name, ok := strings.CutPrefix(args[0], "--package="); ok {
				names = append(names, name)
				args = args[1:]
			} else {
				break
			}
		}
	}
	suffix := ""
	if len(args) > 0 || context != "" {
		suffix = " #" + digest(context+"\x01"+strings.Join(args, "\x00"))
	}
	if len(names) == 0 {
		return []string{kind + suffix}
	}
	for i, name := range names {
		names[i] = kind + " -p " + digest(name) + suffix
	}
	return names
}
func covers(pass, fail string) bool {
	if pass == fail {
		return true
	}
	kind, workspace := strings.CutSuffix(pass, " --workspace")
	return workspace && (fail == kind || strings.HasPrefix(fail, kind+" -p ") && !strings.Contains(fail, " #"))
}
func (w *work) checked(scopes []string, passed bool) {
	if len(scopes) == 0 {
		return
	}
	for _, scope := range scopes {
		if passed {
			for failed := range w.Failed {
				if covers(scope, failed) {
					delete(w.Failed, failed)
				}
			}
		} else {
			w.Failed[scope] = true
		}
	}
	if !passed && !w.Commit {
		w.Due = ""
	} else if passed && len(w.Failed) == 0 {
		w.Due = w.Version
	}
}
