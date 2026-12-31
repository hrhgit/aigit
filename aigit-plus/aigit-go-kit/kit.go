// Package kit 是用 Go 写的 aigit 插件共用的代码：出错的样子、命令行的 -C 和 --json、
// 日志、跑 git 和 aigit。只编进各插件，插件之间仍只经命令和 JSON 来往。
//
// 和 Rust 版 aigit-plugin-kit 格式相同的部分，用 ../aigit-plugin-kit/samples 里的同一批样例核对。
// 只放已经有插件用到的东西，不整个照搬。怎么用见 docs/plugins/go.md。
package kit

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
	"syscall"
	"time"
)

// Error 是给人和程序看的错误：一个错误码和一句话。程序只按 Code 判断。
type Error struct {
	Code    string
	Message string
}

func (e *Error) Error() string { return e.Message }

// Errorf 造一个带错误码的错误。
func Errorf(code, format string, args ...any) error {
	return &Error{Code: code, Message: fmt.Sprintf(format, args...)}
}

// AsError 取出带错误码的错误。系统库的错误没有错误码，记成 io。
func AsError(err error) *Error {
	if e, ok := errors.AsType[*Error](err); ok {
		return e
	}
	return &Error{Code: "io", Message: err.Error()}
}

// IsCode 看错误是不是这个错误码。
func IsCode(err error, code string) bool {
	return err != nil && AsError(err).Code == code
}

func (e *Error) json() any {
	return map[string]any{"ok": false, "error": e.Code, "message": e.Message, "data": nil}
}

// brokenPipe 是读的一头先关掉时的退出码，和 git 一样。
const brokenPipe = 141

// Line 写一行到标准输出。读的一头关掉了就安静退出。
func Line(text string) {
	_, err := io.WriteString(os.Stdout, text+"\n")
	switch {
	case err == nil:
	case errors.Is(err, syscall.EPIPE):
		exitPlugin(brokenPipe)
	default:
		complain("写标准输出出错：%v", err)
	}
}

// complain 写标准错误。写不出去也没有别处可说。
func complain(format string, args ...any) {
	_, _ = fmt.Fprintf(os.Stderr, format+"\n", args...)
}

// compact 写成一行 JSON，键按字母排，和 Rust 插件一样。
func compact(value any) (string, error) {
	data, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		return "", Errorf("json", "%v", err)
	}
	return string(data), nil
}

// NowMS 是现在的 Unix 毫秒数。
func NowMS() uint64 { return uint64(max(0, time.Now().UnixMilli())) }

// UTCTime 把 Unix 秒数写成 `2026-12-30 06:38:49 UTC`。
func UTCTime(secs int64) string {
	return time.Unix(secs, 0).UTC().Format("2006-01-02 15:04:05 UTC")
}

// SystemError 用原插件的系统错误格式，避免把 Go 的操作名和路径混进 JSON。
func SystemError(err error) error {
	if errno, ok := errors.AsType[syscall.Errno](err); ok {
		message := errno.Error()
		if len(message) > 0 {
			message = strings.ToUpper(message[:1]) + message[1:]
		}
		return Errorf("io", "%s (os error %d)", message, errno)
	}
	return err
}
