package kit

import (
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
)

// 和 Rust 共用库一样，按文件身份、长度和修改时间核对配置。包含外部
// 文件时，未出现的路径可能随时生效，直接交给 Git 查询。
type configTable struct {
	files   map[string]FileStamp
	entries []configValue
}
type configValue struct {
	ConfigEntry
	local, bare bool
}

var configTables sync.Map

func (t *configTable) current() bool {
	for path, old := range t.files {
		now, err := Stamp(path)
		if (err != nil && !os.IsNotExist(err)) || old != now {
			return false
		}
	}
	return true
}

func (g *Git) configTable() *configTable {
	if os.Getenv("GIT_CONFIG") != "" {
		return nil
	}
	var env []string
	for _, v := range os.Environ() {
		if strings.HasPrefix(v, "GIT_CONFIG") || strings.HasPrefix(v, "HOME=") || strings.HasPrefix(v, "XDG_CONFIG_HOME=") {
			env = append(env, v)
		}
	}
	key := [2]string{g.CommonDir, strings.Join(env, "\x00")}
	if last, ok := configTables.Load(key); ok && last.(*configTable).current() {
		return last.(*configTable)
	}
	table := &configTable{files: make(map[string]FileStamp)}
	local := filepath.Join(g.CommonDir, "config")
	home, _ := os.UserHomeDir()
	xdg := os.Getenv("XDG_CONFIG_HOME")
	if xdg == "" {
		xdg = filepath.Join(home, ".config")
	}
	for _, path := range []string{
		local, filepath.Join(g.CommonDir, "config.worktree"), filepath.Join(g.CommonDir, "HEAD"),
		filepath.Join(home, ".gitconfig"), filepath.Join(xdg, "git", "config"),
		"/etc/gitconfig", os.Getenv("GIT_CONFIG_SYSTEM"), os.Getenv("GIT_CONFIG_GLOBAL"),
	} {
		if path != "" {
			table.files[path], _ = Stamp(path)
		}
	}
	out, err := g.run(nil, "config", "--null", "--show-scope", "--show-origin", "--list")
	if err != nil || out.code != 0 {
		return nil
	}
	fields := strings.Split(strings.TrimSuffix(string(out.stdout), "\x00"), "\x00")
	if len(fields)%3 != 0 {
		return nil
	}
	reusable := true
	for i := 0; i < len(fields); i += 3 {
		scope, origin, record := fields[i], fields[i+1], fields[i+2]
		name, value, hasValue := strings.Cut(record, "\n")
		if name == "include.path" || strings.HasPrefix(name, "includeif.") {
			reusable = false
		}
		path, isFile := strings.CutPrefix(origin, "file:")
		if isFile {
			if !filepath.IsAbs(path) {
				path = filepath.Join(g.CommonDir, path)
			}
			if _, ok := table.files[path]; !ok {
				table.files[path], _ = Stamp(path)
			}
		}
		table.entries = append(table.entries, configValue{ConfigEntry{name, value}, scope == "local" && path == local, !hasValue})
	}
	if reusable && table.current() {
		configTables.Store(key, table)
	}
	return table
}

var configKey = regexp.MustCompile("^[a-zA-Z0-9-]+\\.(.*\\.)?[a-zA-Z][a-zA-Z0-9-]*$")

func (g *Git) configValues(key string, local bool) ([]configValue, bool) {
	if !configKey.MatchString(key) {
		return nil, false
	}
	table := g.configTable()
	if table == nil {
		return nil, false
	}
	// Git 的小节名区分大小写，节名和最后一段不区分。
	first, last := strings.IndexByte(key, '.'), strings.LastIndexByte(key, '.')
	key = strings.ToLower(key[:first]) + key[first:last] + strings.ToLower(key[last:])
	var result []configValue
	for _, v := range table.entries {
		if (!local || v.local) && v.Key == key {
			result = append(result, v)
		}
	}
	return result, true
}
