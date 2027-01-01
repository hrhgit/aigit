package main

import (
	"os"
	"path/filepath"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func wakeDir(common string) string { return filepath.Join(common, "aigit", "cli", "wake-v1") }

func wakeOwner(common string) (*kit.WakeOwner, error) {
	cmd := kit.Command(common, "")
	if cmd.Err != nil {
		return nil, cmd.Err
	}
	exe := cmd.Path
	if !filepath.IsAbs(exe) {
		exe = filepath.Join(common, exe)
	}
	return &kit.WakeOwner{
		PID: os.Getpid(), Exe: kit.DirKey(exe),
		Global: os.Getenv("GIT_CONFIG_GLOBAL"), NoSystem: os.Getenv("GIT_CONFIG_NOSYSTEM"),
		Home: os.Getenv("HOME"), XDG: os.Getenv("XDG_CONFIG_HOME"),
	}, nil
}

func updateWake(common string, ready *kit.WakeOwner, retiring int) (bool, error) {
	return kit.UpdateWake(wakeDir(common), ready, retiring, func() (int, error) {
		args := []string{"-C", common, "queue", "run", "--background"}
		return kit.SpawnDetached("", args, common, filepath.Join(common, "aigit", "queue.log"))
	})
}
