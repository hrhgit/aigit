package kit

import (
	"encoding/json/jsontext"
	"maps"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"
)

type stamp [2]int64
type snapshot struct {
	Format int            `json:"format"`
	ReadAt int64          `json:"read_at"`
	Answer jsontext.Value `json:"answer"`
	Basis  struct {
		Program [2]jsontext.Value  `json:"program"`
		Env     map[string]string  `json:"env"`
		Files   map[string]*stamp  `json:"files"`
		Refs    map[string]*string `json:"refs"`
		Locks   []struct {
			Path  string  `json:"path"`
			Guard *string `json:"probe_guard"`
		} `json:"locks"`
	} `json:"basis"`
}

func (g *Git) pluginPath(name string) string {
	for _, key := range []string{"program", "registered"} {
		value, err := g.Config("aigit." + name + "." + key)
		if err == nil && value != nil {
			return *value
		}
	}
	root := os.Getenv("AIGIT_INSTALL_ROOT")
	if root == "" {
		home, _ := os.UserHomeDir()
		root = filepath.Join(home, ".local", "aigit")
	}
	dirs, _ := g.ConfigAll("aigit.pluginPath", false)
	program := "aigit-" + name
	for _, dir := range append([]string{filepath.Join(root, "bin")}, dirs...) {
		if !filepath.IsAbs(dir) {
			continue
		}
		if file, err := exec.LookPath(filepath.Join(dir, program)); err == nil {
			return file
		}
	}
	file, _ := exec.LookPath(program)
	return file
}
func matchesFile(path string, want *stamp) bool {
	if !filepath.IsAbs(path) {
		return false
	}
	info, err := os.Stat(path)
	if err != nil {
		return os.IsNotExist(err) && want == nil
	}
	return want != nil && *want == (stamp{info.ModTime().UnixNano(), info.Size()})
}
func idle(path string, guard *string) bool {
	if !filepath.IsAbs(path) {
		return false
	}
	if guard != nil {
		if !filepath.IsAbs(*guard) {
			return false
		}
		f, err := os.OpenFile(*guard, os.O_RDWR, 0)
		if os.IsNotExist(err) {
			_, err = os.Lstat(path)
			return os.IsNotExist(err)
		}
		if err != nil {
			return false
		}
		defer func() { _ = f.Close() }()
		if held, err := lock(f, false); err != nil || !held {
			return false
		}
	}
	info, err := os.Lstat(path)
	if err != nil {
		return os.IsNotExist(err)
	}
	if !info.Mode().IsRegular() {
		return false
	}
	f, err := os.OpenFile(path, os.O_RDWR, 0)
	if err != nil {
		return false
	}
	defer func() { _ = f.Close() }()
	held, err := lock(f, false)
	return err == nil && held
}

// StatusSnapshot 只用一分钟内、程序和读过的依据仍一致、锁都空着的回答。
func (g *Git) StatusSnapshot(name string) jsontext.Value {
	if os.Getenv("AIGIT_NO_SNAPSHOT") != "" {
		return nil
	}
	data, err := os.ReadFile(filepath.Join(g.DataDir(), name, "status-snapshot.json"))
	var saved snapshot
	if err != nil || Decode(data, &saved) != nil || saved.Format != 2 || saved.Answer.Kind() != '{' {
		return nil
	}
	if age := time.Now().Unix() - saved.ReadAt; age < 0 || age > 60 {
		return nil
	}
	basis := saved.Basis
	var file string
	var info stamp
	if Decode(basis.Program[0], &file) != nil || Decode(basis.Program[1], &info) != nil {
		return nil
	}
	program, err := filepath.EvalSymlinks(g.pluginPath(name))
	if err != nil || program != file || !matchesFile(file, &info) {
		return nil
	}
	env := map[string]string{}
	for _, pair := range os.Environ() {
		k, v, _ := strings.Cut(pair, "=")
		if k == "HOME" || k == "XDG_CONFIG_HOME" || strings.HasPrefix(k, "GIT_CONFIG") {
			env[k] = v
		}
	}
	if !maps.Equal(env, basis.Env) {
		return nil
	}
	for path, stamp := range basis.Files {
		if !matchesFile(path, stamp) {
			return nil
		}
	}
	for name, want := range basis.Refs {
		if !strings.HasPrefix(name, "refs/") || filepath.ToSlash(filepath.Clean(name)) != name {
			return nil
		}
		got, err := g.ReadRef(name)
		if err != nil || !same(got, want) {
			return nil
		}
	}
	for _, l := range basis.Locks {
		if !idle(l.Path, l.Guard) {
			return nil
		}
	}
	return saved.Answer
}
