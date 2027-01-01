// Extract hints from one historical package. A hint never rejects a candidate.
package main

import (
	"encoding/json"
	"fmt"
	"go/ast"
	"go/build"
	"go/parser"
	"go/token"
	"os"
	"path/filepath"
	"sort"
	"strings"
)

type names struct {
	Defines []string
	Uses    []string
	Members []string
	Selects []string
}

// A selector name might belong to another type or to an external package.
// It is evidence for a forecast only, even when it is unique here.
func (n *names) visit(node ast.Node) bool {
	switch v := node.(type) {
	case *ast.StructType:
		for _, field := range v.Fields.List {
			for _, name := range field.Names {
				n.Members = append(n.Members, name.Name)
			}
		}
	case *ast.FuncDecl:
		if v.Recv != nil {
			n.Members = append(n.Members, v.Name.Name)
		}
	case *ast.SelectorExpr:
		n.Selects = append(n.Selects, v.Sel.Name)
	case *ast.KeyValueExpr:
		if key, ok := v.Key.(*ast.Ident); ok {
			n.Selects = append(n.Selects, key.Name)
		}
	}
	return true
}

func scan(dir string) (map[string]names, error) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return nil, err
	}
	files := make(map[string]names)
	for _, entry := range entries {
		base := entry.Name()
		if entry.IsDir() || !strings.HasSuffix(base, ".go") || strings.HasSuffix(base, "_test.go") {
			continue
		}
		active, err := build.Default.MatchFile(dir, base)
		if err != nil {
			return nil, err
		}
		if !active {
			continue
		}
		file, err := parser.ParseFile(token.NewFileSet(), filepath.Join(dir, base), nil, 0)
		if err != nil {
			return nil, err
		}
		// The parser resolves names locally within a file. Other names can
		// refer to another file, a builtin or an import. Keep these as hints.
		symbols := names{}
		ast.Inspect(file, symbols.visit)
		for name := range file.Scope.Objects {
			if name != "init" && name != "_" {
				symbols.Defines = append(symbols.Defines, name)
			}
		}
		sort.Strings(symbols.Defines)
		for _, id := range file.Unresolved {
			symbols.Uses = append(symbols.Uses, id.Name)
		}
		files[base] = symbols
	}
	return files, nil
}

func main() {
	enc := json.NewEncoder(os.Stdout)
	for _, dir := range os.Args[1:] {
		files, err := scan(dir)
		if err == nil {
			err = enc.Encode(files)
		}
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
	}
}
