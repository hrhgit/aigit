package agy

import (
	"os/exec"
	"slices"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
)

func TestWakeEnvironment(t *testing.T) {
	t.Setenv(wakeEnv, "parent")
	t.Setenv("ANTIGRAVITY_SERVER_CSRF_TOKEN", "")
	last := "parent"
	for range 2 {
		cmd := exec.Command("agy")
		h := Host{}
		h.Prepare(cmd)
		if !slices.Contains(cmd.Args, "--no-server") || !h.Private(wakeEnv) {
			t.Fatal("没有为本次启动单独设置服务")
		}
		for _, pair := range cmd.Environ() {
			key, v, _ := strings.Cut(pair, "=")
			if key == wakeEnv {
				t.Setenv(key, v)
			}
		}
		token := address(&payload{}, wire.NewHook("agy").Env)["token"]
		if token == "" || token == last || !slices.Contains(cmd.Environ(), "ANTIGRAVITY_SERVER_CSRF_TOKEN="+token) {
			t.Fatal("本轮宿主与 hook 必须拿到同一个新口令")
		}
		last = token
	}
}
