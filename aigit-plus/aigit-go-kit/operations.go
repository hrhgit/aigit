package kit

import (
	"errors"
	"hash/fnv"
	"os"
	"os/exec"
	"path"
	"regexp"
	"strings"
	"unicode"
)

// FNV1a64 和 Rust 共用库按相同字节计算候选号。
func FNV1a64(s string) uint64 {
	h := fnv.New64a()
	_, _ = h.Write([]byte(s))
	return h.Sum64()
}

var drive = regexp.MustCompile("^[a-zA-Z]:")

// NormalizeRelPath 把仓库相对路径统一为斜线分隔，无效路径返回空串。
func NormalizeRelPath(raw string) string {
	raw = strings.ReplaceAll(strings.TrimSpace(raw), "\\", "/")
	if drive.MatchString(raw) || strings.HasPrefix(raw, "/") {
		return ""
	}
	clean := path.Clean(raw)
	if clean == "." || clean == ".." || strings.HasPrefix(clean, "../") {
		return ""
	}
	return clean
}

// Trailers 只取提交说明最后一段中以指定键开头的行。
func Trailers(message, key string) []string {
	var values []string
	for line := range strings.SplitSeq(strings.TrimRightFunc(message, unicode.IsSpace), "\n") {
		if strings.TrimSpace(line) == "" {
			values = nil
		}
		if value, ok := strings.CutPrefix(line, key+": "); ok {
			values = append(values, strings.TrimSpace(value))
		}
	}
	return values
}

func (g *Git) ConfigAll(key string, local bool) ([]string, error) {
	if entries, ok := g.configValues(key, local); ok {
		var values []string
		for _, v := range entries {
			if !local && strings.TrimSpace(v.Value) == "" {
				values = nil
			} else if v.Value != "" {
				values = append(values, v.Value)
			}
		}
		return values, nil
	}
	args := []string{"config", "--null"}
	if local {
		args = append(args, "--local")
	}
	out, err := g.run(nil, append(args, "--get-all", key)...)
	if err != nil {
		return nil, err
	}
	if out.code != 0 && out.code != 1 {
		return nil, Errorf("git", "读配置 %s 失败：%s", key, out.stderr)
	}
	if len(out.stdout) == 0 {
		return nil, nil
	}
	var values []string
	for v := range strings.SplitSeq(strings.TrimSuffix(string(out.stdout), "\x00"), "\x00") {
		if !local && strings.TrimSpace(v) == "" {
			values = nil
		} else if v != "" {
			values = append(values, v)
		}
	}
	return values, nil
}
func (g *Git) ConfigBool(key string, defaultValue bool) (bool, error) {
	if entries, ok := g.configValues(key, false); ok {
		if len(entries) == 0 {
			return defaultValue, nil
		}
		last := entries[len(entries)-1]
		switch strings.ToLower(last.Value) {
		case "":
			return last.bare, nil
		case "1", "on", "true", "yes":
			return true, nil
		case "0", "off", "false", "no":
			return false, nil
		}
	}
	out, err := g.run(nil, "config", "--type=bool", "--get", key)
	if err != nil {
		return false, err
	}
	if out.code == 1 {
		return defaultValue, nil
	}
	if out.code != 0 {
		return false, Errorf("config", "读配置 %s 失败：%s", key, out.stderr)
	}
	return out.text() == "true", nil
}

const DaemonPrefix = "aigit.daemon."
const DaemonProtocol = "v1"

func (g *Git) Daemon(name string, enabled bool) (bool, error) {
	key := DaemonPrefix + name
	if enabled {
		registered, err := g.DaemonRegistered(name)
		if err != nil || registered {
			return false, err
		}
		return true, g.SetConfig(key, DaemonProtocol)
	}
	return g.UnsetLocalConfig(key)
}

// UnsetLocalConfig 清掉本仓库的所有同名配置，原来没有时返回 false。
func (g *Git) UnsetLocalConfig(key string) (bool, error) {
	out, err := g.run(nil, "config", "--local", "--unset-all", key)
	if err != nil || out.code == 5 {
		return false, err
	}
	if out.code != 0 {
		return false, Errorf("git", "清除配置 %s 失败：%s", key, out.stderr)
	}
	return true, nil
}
func (g *Git) DaemonRegistered(name string) (bool, error) {
	values, err := g.ConfigAll(DaemonPrefix+name, true)
	return len(values) > 0 && values[len(values)-1] == DaemonProtocol, err
}
func (g *Git) Commit(name string) (string, error) {
	out, err := g.run(nil, "rev-parse", "--verify", "--quiet", name+"^{commit}")
	if err != nil || out.code != 0 {
		return "", err
	}
	return out.text(), nil
}

// WorkGit 按当前工作目录的 git-dir 运行，临时索引和字面路径由调用方指定。
func (g *Git) WorkGit(dir, what string, env []string, input []byte, args ...string) ([]byte, int, error) {
	cmd := gitCommand(dir, append([]string{"--git-dir=" + g.GitDir, "--work-tree=" + dir}, args...), env...)
	out, err := run(cmd, input)
	if err != nil {
		return nil, -1, Errorf("git", "无法启动 git：%v", SystemError(err))
	}
	if out.code != 0 {
		return out.stdout, out.code, Errorf("git", "%s 失败：%s", what, out.stderr)
	}
	return out.stdout, out.code, nil
}
func GitAt(dir, what string, env []string, input []byte, args ...string) ([]byte, error) {
	cmd := gitCommand(dir, args, env...)
	out, err := run(cmd, input)
	if err != nil {
		return nil, Errorf("git", "无法启动 git：%v", SystemError(err))
	}
	if out.code != 0 {
		return nil, Errorf("git", "%s 失败：%s", what, out.stderr)
	}
	return out.stdout, nil
}
func AigitPipe(dir string, args ...string) error {
	cmd := exec.Command(aigitProgram(), args...)
	cmd.Dir, cmd.Env = dir, cleanEnv()
	cmd.Stdout, cmd.Stderr = os.Stdout, os.Stderr
	err := cmd.Run()
	if exit, ok := errors.AsType[*exec.ExitError](err); ok {
		code := exit.ExitCode()
		if code < 0 {
			code = 1
		}
		exitPlugin(code)
	}
	if err != nil {
		return Errorf("aigit", "%v", SystemError(err))
	}
	return nil
}
func PluginStatus(dir, name string, into any) error {
	cmd := exec.Command(aigitProgram(), name, "status", "--json")
	cmd.Dir, cmd.Env = dir, cleanEnv("AIGIT_IN_PLUGIN_STATUS=1")
	out, err := run(cmd, nil)
	if err != nil {
		return err
	}
	decodeErr := Decode(out.stdout, into)
	if out.code != 0 {
		return Errorf("aigit", "aigit %s 没有给出成功回答", name)
	}
	return decodeErr
}
func TellResponsible(dir, change, key, text string) error {
	var shown struct {
		Dir struct {
			Path string `json:"path"`
			Gone bool   `json:"gone"`
		} `json:"dir"`
	}
	if err := Aigit(dir, &shown, "show", change, "--json"); err != nil {
		return err
	}
	if shown.Dir.Gone {
		return Errorf("dir_gone", "目录已消失")
	}
	return Aigit(dir, &struct{}{}, "-C", shown.Dir.Path, "agent", "tell", "--key", key, "--to-responsible", "--todo", "--text", text, "--json")
}
func (a *App) FailPaths(err error, paths []string) {
	if a.JSON {
		e := AsError(err)
		a.Say(map[string]any{"ok": false, "error": e.Code, "message": e.Message, "data": map[string]any{"paths": paths}}, "")
		exitPlugin(1)
	}
	a.Fail(err)
}
func (a *App) Required(command string, missing, usage []string) {
	if len(missing) == 0 {
		return
	}
	a.UsageError("the following required arguments were not provided:\n  "+strings.Join(missing, "\n  "), a.Name+" "+command+" "+strings.Join(usage, " "))
}

// AigitOutput 保留失败时的结构化回答，供调用者处理冲突等结果。
func AigitOutput(dir string, args ...string) ([]byte, int, error) {
	out, err := aigit(dir, nil, args...)
	return out.stdout, out.code, err
}
