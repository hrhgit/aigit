package kit

import (
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
)

type ConfigEntry struct{ Key, Value string }

// ConfigRegexp 一次取齐匹配的配置，保留重复项和顺序。
func (g *Git) ConfigRegexp(pattern string, local bool) ([]ConfigEntry, error) {
	// 插件使用的锚定键名和前缀。其他表达式保留 Git 的匹配规则。
	if strings.HasPrefix(pattern, "^") && !strings.ContainsAny(pattern, "[]{}") {
		if re, err := regexp.CompilePOSIX(pattern); err == nil {
			if table := g.configTable(); table != nil {
				var entries []ConfigEntry
				for _, v := range table.entries {
					if (!local || v.local) && re.MatchString(v.Key) {
						entries = append(entries, v.ConfigEntry)
					}
				}
				return entries, nil
			}
		}
	}
	args := []string{"config", "--null"}
	if local {
		args = append(args, "--local")
	}
	out, err := g.run(nil, append(args, "--get-regexp", pattern)...)
	if err != nil {
		return nil, err
	}
	if out.code != 0 && out.code != 1 {
		return nil, Errorf("config", "读配置失败：%s", out.stderr)
	}
	var entries []ConfigEntry
	for record := range strings.SplitSeq(string(out.stdout), "\x00") {
		if record == "" {
			continue
		}
		key, value, _ := strings.Cut(record, "\n")
		entries = append(entries, ConfigEntry{key, value})
	}
	return entries, nil
}

// PluginLocator 按显式路径、登记路径、安装目录、pluginPath、PATH 的次序找程序。
type PluginLocator struct {
	programs map[string]string
	dirs     []string
}

func (g *Git) Plugins() PluginLocator {
	entries, _ := g.ConfigRegexp(`^aigit\.(pluginpath|.+\.(program|registered))$`, false)
	root := os.Getenv("AIGIT_INSTALL_ROOT")
	if root == "" && HomeDir() != "" {
		root = filepath.Join(HomeDir(), ".local", "aigit")
	}
	return pluginLocator(entries, root, os.Getenv("PATH"))
}

func pluginLocator(entries []ConfigEntry, root, path string) PluginLocator {
	l := PluginLocator{programs: map[string]string{}}
	if root != "" {
		if abs, err := filepath.Abs(root); err == nil {
			l.dirs = append(l.dirs, filepath.Join(abs, "bin"))
		}
	}
	explicit := map[string]string{}
	var dirs []string
	for _, entry := range entries {
		value := strings.TrimSpace(entry.Value)
		key := strings.TrimPrefix(entry.Key, "aigit.")
		if key == "pluginpath" {
			if value != "" && filepath.IsAbs(value) && !slices.Contains(dirs, value) && isDir(value) {
				dirs = append(dirs, value)
			}
			continue
		}
		name := strings.TrimSuffix(key, ".registered")
		targets := l.programs
		if strings.HasSuffix(key, ".program") {
			targets = explicit
			name = strings.TrimSuffix(key, ".program")
		}
		if value == "" {
			delete(targets, name)
		} else {
			targets[name] = value
		}
	}
	l.dirs = append(l.dirs, dirs...)
	for name, v := range explicit {
		l.programs[name] = v
	}
	for _, dir := range filepath.SplitList(path) {
		if filepath.IsAbs(dir) {
			l.dirs = append(l.dirs, dir)
		}
	}
	return l
}

func (l PluginLocator) Find(name string) string {
	if path, ok := l.programs[name]; ok {
		if info, err := os.Stat(path); err == nil && info.Mode().IsRegular() {
			return path
		}
		return ""
	}
	for _, dir := range l.dirs {
		if exe, err := exec.LookPath(filepath.Join(dir, "aigit-"+name)); err == nil {
			return exe
		}
	}
	return ""
}
