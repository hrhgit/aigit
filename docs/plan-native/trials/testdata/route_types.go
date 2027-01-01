// Compare candidate versions of a single pure Go package on the host platform.
// Keep its imports and parsed files for the duration of this experiment only.
package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/build"
	"go/importer"
	"go/parser"
	"go/token"
	"go/types"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
	"strings"
)

type version struct {
	bit          uint64
	old, current *ast.File
}

type batch struct {
	files     []version
	positions *token.FileSet
	config    types.Config
	path      string
}

func readFiles(fset *token.FileSet, dir string) (map[string]*ast.File, error) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return nil, err
	}
	files := make(map[string]*ast.File)
	for _, entry := range entries {
		name := entry.Name()
		if entry.IsDir() || !strings.HasSuffix(name, ".go") || strings.HasSuffix(name, "_test.go") {
			continue
		}
		active, err := build.Default.MatchFile(dir, name)
		if err != nil {
			return nil, err
		}
		if !active {
			continue
		}
		file, err := parser.ParseFile(fset, filepath.Join(dir, name), nil, parser.SkipObjectResolution)
		if err != nil {
			return nil, err
		}
		files[name] = file
	}
	return files, nil
}

// Load compiler metadata for dependencies of either version. The package
// being examined is excluded: go list must not pre-build a candidate.
func imports(fset *token.FileSet, files []version, target string) (types.Importer, error) {
	paths := map[string]bool{}
	for _, pair := range files {
		for _, file := range []*ast.File{pair.old, pair.current} {
			if file == nil {
				continue
			}
			for _, spec := range file.Imports {
				name, err := strconv.Unquote(spec.Path.Value)
				if err != nil {
					return nil, err
				}
				if name == "C" || name == target {
					return nil, fmt.Errorf("unsupported import %q", name)
				}
				paths[name] = true
			}
		}
	}
	var names []string
	for path := range paths {
		names = append(names, path)
	}
	sort.Strings(names)
	exports := make(map[string]string)
	if len(names) > 0 {
		args := []string{"list", "-buildvcs=false", "-deps", "-export", "-json=ImportPath,Export"}
		cmd := exec.Command("go", append(args, names...)...)
		cmd.Stderr = os.Stderr
		raw, err := cmd.Output()
		if err != nil {
			return nil, err
		}
		decoder := json.NewDecoder(bytes.NewReader(raw))
		for decoder.More() {
			var dep struct{ ImportPath, Export string }
			if err := decoder.Decode(&dep); err != nil {
				return nil, err
			}
			if dep.ImportPath == target {
				return nil, fmt.Errorf("dependency reaches %s", target)
			}
			exports[dep.ImportPath] = dep.Export
		}
	}
	imp := importer.ForCompiler(fset, "gc", func(path string) (io.ReadCloser, error) { return os.Open(exports[path]) })
	// An unavailable dependency is a failed experiment, not a verdict on a mask.
	for _, name := range names {
		if _, err := imp.Import(name); err != nil {
			return nil, err
		}
	}
	return imp, nil
}

func prepare(parent, dir string, paths []string) (batch, error) {
	b := batch{positions: token.NewFileSet(), path: "github.com/hrhgit/aigit/" + dir}
	old, err := readFiles(b.positions, filepath.Join(parent, dir))
	if err != nil {
		return b, err
	}
	current, err := readFiles(b.positions, dir)
	if err != nil {
		return b, err
	}
	pairs := make(map[string]version)
	for name, file := range current {
		pairs[name] = version{current: file, old: file}
	}
	for i, path := range paths {
		if i >= 64 || filepath.Dir(path) != dir {
			return b, fmt.Errorf("invalid file %d %s", i, path)
		}
		name := filepath.Base(path)
		pairs[name] = version{uint64(1) << i, old[name], current[name]}
	}
	var names []string
	for name := range pairs {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		b.files = append(b.files, pairs[name])
	}
	imp, err := imports(b.positions, b.files, b.path)
	if err != nil {
		return b, err
	}
	b.config = types.Config{Importer: imp, Sizes: types.SizesFor("gc", runtime.GOARCH)}
	return b, nil
}

func (b *batch) check(mask uint64) bool {
	var selected []*ast.File
	for _, pair := range b.files {
		file := pair.current
		if pair.bit != 0 && mask&pair.bit == 0 {
			file = pair.old
		}
		if file != nil {
			selected = append(selected, file)
		}
	}
	if len(selected) == 0 {
		return false
	}
	pkg, err := b.config.Check(b.path, b.positions, selected, nil)
	if err != nil {
		return false
	}
	// A main package needs a main function even if all expressions type check.
	if pkg.Name() == "main" {
		_, ok := pkg.Scope().Lookup("main").(*types.Func)
		return ok
	}
	return true
}

func serve() error {
	if len(os.Args) < 4 {
		return fmt.Errorf("usage: route_types parent package file ...")
	}
	b, err := prepare(os.Args[1], os.Args[2], os.Args[3:])
	if err != nil {
		return err
	}
	dec, enc := json.NewDecoder(os.Stdin), json.NewEncoder(os.Stdout)
	for {
		var mask uint64
		err := dec.Decode(&mask)
		if err == io.EOF {
			return nil
		}
		if err != nil {
			return err
		}
		if err := enc.Encode(b.check(mask)); err != nil {
			return err
		}
	}
}

func main() {
	if err := serve(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
