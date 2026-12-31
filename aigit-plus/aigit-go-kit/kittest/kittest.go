// Package kittest 是 Go 插件的测试夹具：编出真实的 aigit 和插件程序，在隔离的临时仓库里跑。
package kittest

import (
	"bytes"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"sync"
	"testing"
)

// Repo 是一个隔离的临时仓库，有自己的 HOME、git 配置和 PATH。
type Repo struct {
	// Env 加在隔离环境之后，给需要指定会话的用例用。
	Env  []string
	Root string // 临时目录
	Dir  string // 仓库
	bin  string
	t    *testing.T
}

// Out 是一条命令的结果。JSON 是标准输出读成的，读不出时是 nil。
type Out struct {
	Code   int
	Stdout string
	Stderr string
	JSON   map[string]any
}

// Error 是回答里的错误码，没有就是空的。
func (o Out) Error() string {
	code, _ := o.JSON["error"].(string)
	return code
}

// Workspace 是源码仓库的根。
func Workspace(t *testing.T) string {
	t.Helper()
	out, err := exec.Command("go", "env", "GOMOD").Output()
	if err != nil {
		t.Fatalf("找不到仓库根：%v", err)
	}
	return filepath.Dir(strings.TrimSpace(string(out)))
}

var built sync.Map // 程序名 -> func() (string, error)，每个测试进程只编一次

// Program 编出一个程序，给出它的路径。goDir 是 Go 插件相对仓库根的目录，Rust 程序写空的。
func Program(t *testing.T, name, goDir string) string {
	t.Helper()
	root := Workspace(t)
	build, _ := built.LoadOrStore(name, sync.OnceValues(func() (string, error) {
		if goDir == "" {
			return cargoBuild(root, name)
		}
		// 几个测试进程可能同时编，各写各的再换上去。跑的都是 Install 复制出来的那份。
		path := filepath.Join(root, "target", "go", exe(name))
		mine := fmt.Sprintf("%s.%d", path, os.Getpid())
		program := "go"
		args := []string{"build", "-o", mine, "./" + goDir}
		if _, err := os.Stat(filepath.Join(root, ".aigit/warm")); runtime.GOOS == "darwin" && err == nil {
			program = "sh"
			args = append([]string{".aigit/warm", "go"}, args...)
		}
		err := command(root, program, args...)
		if err == nil {
			err = os.Rename(mine, path)
		}
		return path, err
	}))
	path, err := build.(func() (string, error))()
	if err != nil {
		t.Fatalf("编 %s 失败：%v", name, err)
	}
	return path
}

func exe(name string) string {
	if runtime.GOOS == "windows" {
		return name + ".exe"
	}
	return name
}

func command(dir, program string, args ...string) error {
	cmd := exec.Command(program, args...)
	cmd.Dir = dir
	if out, err := cmd.CombinedOutput(); err != nil {
		return errors.Join(err, errors.New(string(out)))
	}
	return nil
}

func cargoBuild(root, name string) (string, error) {
	// 宿主适配器的包叫 aigit-host-<家>，程序叫 aigit-agent-<家>，其余同名。
	pack := name
	if host, found := strings.CutPrefix(name, "aigit-agent-"); found {
		pack = "aigit-host-" + host
	}
	cmd := exec.Command("cargo", "build", "-q", "-p", pack, "--bin", name, "--message-format=json")
	cmd.Dir, cmd.Stderr = root, os.Stderr
	out, err := cmd.Output()
	if err != nil {
		return "", err
	}
	for line := range bytes.Lines(out) {
		var message struct {
			Executable *string `json:"executable"`
		}
		if json.Unmarshal(line, &message) == nil && message.Executable != nil {
			return *message.Executable, nil
		}
	}
	return "", errors.New("cargo 没有给出编好的程序在哪")
}

// New 建一个临时仓库，bin 里有 aigit。还没有提交，也没有 aigit init。
func New(t *testing.T) *Repo {
	t.Helper()
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	r := &Repo{Root: root, Dir: filepath.Join(root, "repo"), bin: filepath.Join(root, "bin"), t: t}
	r.Write(filepath.Join(root, "gitconfig"),
		"[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n")
	r.Install("aigit", Program(t, "aigit", ""))
	r.Git("init", "-q", r.Dir)
	return r
}

// Install 把程序放进这个仓库用的 PATH。
func (r *Repo) Install(name, from string) {
	r.t.Helper()
	data, err := os.ReadFile(from)
	if err == nil {
		err = errors.Join(os.MkdirAll(r.bin, 0o777), os.WriteFile(filepath.Join(r.bin, exe(name)), data, 0o777))
	}
	if err != nil {
		r.t.Fatal(err)
	}
}

// Write 写一个文件，没有的目录一起建。
func (r *Repo) Write(path, text string) {
	r.t.Helper()
	if err := errors.Join(os.MkdirAll(filepath.Dir(path), 0o777), os.WriteFile(path, []byte(text), 0o666)); err != nil {
		r.t.Fatal(err)
	}
}

// env 只带必需的几项，外面的会话、git 和 aigit 设置都进不来。
func (r *Repo) env() []string {
	path := []string{r.bin}
	for _, dir := range filepath.SplitList(os.Getenv("PATH")) {
		if _, err := os.Stat(filepath.Join(dir, exe("aigit"))); err != nil {
			path = append(path, dir)
		}
	}
	env := []string{
		"PATH=" + strings.Join(path, string(filepath.ListSeparator)),
		"HOME=" + r.Root, "USERPROFILE=" + r.Root, "XDG_CONFIG_HOME=" + filepath.Join(r.Root, ".config"),
		"GIT_CONFIG_GLOBAL=" + filepath.Join(r.Root, "gitconfig"), "GIT_CONFIG_NOSYSTEM=1",
		"AIGIT_NO_RUNNER=1", "AIGIT_NO_SERVICE=1",
	}
	for _, name := range []string{"SystemRoot", "PATHEXT", "TMPDIR", "TEMP", "TMP", "AIGIT_NO_LIB"} {
		if value, set := os.LookupEnv(name); set {
			env = append(env, name+"="+value)
		}
	}
	return env
}

// Command 准备好在 dir 里跑 bin 或 PATH 上的程序，给要自己管进程的测试用。
func (r *Repo) Command(dir, program string, args ...string) *exec.Cmd {
	if own := filepath.Join(r.bin, exe(program)); exists(own) {
		program = own
	}
	cmd := exec.Command(program, args...)
	cmd.Dir, cmd.Env = dir, append(r.env(), r.Env...)
	return cmd
}

// Run 在 dir 里跑 bin 或 PATH 上的程序。
func (r *Repo) Run(dir, program string, args ...string) Out {
	r.t.Helper()
	var stdout, stderr bytes.Buffer
	cmd := r.Command(dir, program, args...)
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	if err := cmd.Run(); cmd.ProcessState == nil {
		r.t.Fatalf("没能启动 %s：%v", program, err)
	}
	out := Out{Code: cmd.ProcessState.ExitCode(), Stdout: stdout.String(), Stderr: stderr.String()}
	_ = json.Unmarshal(stdout.Bytes(), &out.JSON)
	return out
}

func exists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

// Git 跑一条 git，失败就算测试失败。
func (r *Repo) Git(args ...string) string {
	r.t.Helper()
	dir := r.Dir
	if !exists(dir) {
		dir = r.Root
	}
	out := r.Run(dir, "git", args...)
	if out.Code != 0 {
		r.t.Fatalf("git %v 失败：%s", args, out.Stderr)
	}
	return strings.TrimSpace(out.Stdout)
}

// Aigit 在仓库里跑一条 aigit，带上 --json，失败就算测试失败。
func (r *Repo) Aigit(args ...string) map[string]any {
	r.t.Helper()
	if !slices.Contains(args, "--json") {
		args = append(args, "--json")
	}
	out := r.Run(r.Dir, "aigit", args...)
	if out.Code != 0 || out.JSON["ok"] != true {
		r.t.Fatalf("aigit %v 失败：%s%s", args, out.Stdout, out.Stderr)
	}
	return out.JSON
}
