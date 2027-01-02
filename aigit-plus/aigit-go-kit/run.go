package kit

import (
	"bytes"
	"encoding/json/v2"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
)

// mainRef 是主干：中心自己的引用。
const mainRef = "refs/aigit/main"

// locationVars 会让 git 去别处找仓库，见 docs/plugins/environment.md。跑 git 和 aigit 时
// 一律去掉，只看给它的目录。
var locationVars = []string{
	"GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR",
	"GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_PREFIX", "AIGIT_DIR",
}

func cleanEnv(extra ...string) []string {
	env := slices.DeleteFunc(os.Environ(), func(pair string) bool {
		name, _, _ := strings.Cut(pair, "=")
		return slices.Contains(locationVars, name)
	})
	return append(env, extra...)
}

type output struct {
	code   int
	stdout []byte
	stderr string
}

func (o output) text() string { return strings.TrimRight(string(o.stdout), " \t\r\n") }

// run 跑完一条命令。退出码不是 0 不算错，交给调用的一方看；没能启动才是错。
func run(cmd *exec.Cmd, input []byte) (output, error) {
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	if input != nil {
		cmd.Stdin = bytes.NewReader(input)
	}
	err := cmd.Run()
	// 对方没读完输入就退出也不算没能启动。
	if _, exited := errors.AsType[*exec.ExitError](err); err != nil && !exited && cmd.ProcessState == nil {
		return output{}, err
	}
	return output{code: cmd.ProcessState.ExitCode(), stdout: stdout.Bytes(), stderr: strings.TrimSpace(stderr.String())}, nil
}

// aigitProgram 是叫起我们的那个 aigit：AIGIT_EXE，不然是同一个目录里的，再不然查 PATH。
func aigitProgram() string {
	if exe := os.Getenv("AIGIT_EXE"); exe != "" {
		return exe
	}
	var dirs []string
	if strings.ContainsRune(os.Args[0], filepath.Separator) {
		if invoked, err := filepath.Abs(os.Args[0]); err == nil {
			dirs = append(dirs, filepath.Dir(invoked))
		}
	}
	if real, err := os.Executable(); err == nil {
		dirs = append(dirs, filepath.Dir(real))
	}
	for _, dir := range dirs {
		if found, err := exec.LookPath(filepath.Join(dir, "aigit")); err == nil {
			return found
		}
	}
	return "aigit"
}

// Command 为需要自管子进程或管道的调用方准备 aigit 命令，program 为空就找 aigit。
func Command(dir, program string, args ...string) *exec.Cmd {
	if program == "" {
		program = aigitProgram()
	}
	cmd := exec.Command(program, args...)
	cmd.Dir, cmd.Env = dir, cleanEnv()
	return cmd
}

func aigit(dir string, input []byte, args ...string) (output, error) {
	cmd := Command(dir, "", args...)
	out, err := run(cmd, input)
	if err != nil {
		return out, Errorf("aigit", "无法启动 %s：%v", cmd.Args[0], err)
	}
	return out, nil
}

// Aigit 在 dir 里跑一条 aigit，把标准输出的 JSON 读进 into。退出码不是 0，或回答里
// 没有说 ok，就给出它报的错误。
func Aigit(dir string, into any, args ...string) error {
	return AigitWithInput(dir, nil, into, args...)
}

// AigitWithInput 把 input 送到标准输入，按 Aigit 的规则检查退出码和回答。
func AigitWithInput(dir string, input []byte, into any, args ...string) error {
	out, err := aigit(dir, input, args...)
	if err != nil {
		return err
	}
	return answer(out, into, "aigit "+strings.Join(args, " "))
}

// Checked 和 Aigit 一样检查来自标准输入或一批回答中一项的 ok 和错误码。
func Checked(data []byte, into any, what string) error {
	return answer(output{stdout: data}, into, what)
}

// 成功的回答里 message、error 可以是任意内容，比如 aigit message send 的 message
// 是整条消息。只有失败时才把它们当文字读。
func answer(out output, into any, what string) error {
	var said struct {
		OK      any `json:"ok"`
		Error   any `json:"error"`
		Message any `json:"message"`
	}
	bad := json.Unmarshal(out.stdout, &said)
	if bad == nil && out.code == 0 && said.OK == true {
		return Decode(out.stdout, into)
	}
	code, message := "aigit", out.stderr
	if text, _ := said.Error.(string); text != "" {
		code = text
	}
	if text, _ := said.Message.(string); text != "" {
		message = text
	}
	if message == "" {
		message = what + " 没有给出回答"
	}
	return &Error{Code: code, Message: message}
}
