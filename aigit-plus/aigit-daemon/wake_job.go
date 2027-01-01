package main

import (
	"bytes"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type wakeOwner struct {
	PID      int    `json:"pid"`
	Exe      string `json:"exe"`
	Global   string `json:"global"`
	NoSystem string `json:"nosystem"`
	Home     string `json:"home"`
	XDG      string `json:"xdg"`
}

type wakeJob struct {
	Key string `json:"key"`
	PID int    `json:"pid"`
}

func wakeDir(common string) string { return filepath.Join(common, "aigit", "cli", "wake-v1") }

func ownerJSON(common string) ([]byte, error) {
	cmd := kit.Command(common, "")
	if cmd.Err != nil {
		return nil, cmd.Err
	}
	exe := cmd.Path
	if !filepath.IsAbs(exe) {
		exe = filepath.Join(common, exe)
	}
	return json.Marshal(wakeOwner{
		PID: os.Getpid(), Exe: kit.DirKey(exe),
		Global: os.Getenv("GIT_CONFIG_GLOBAL"), NoSystem: os.Getenv("GIT_CONFIG_NOSYSTEM"),
		Home: os.Getenv("HOME"), XDG: os.Getenv("XDG_CONFIG_HOME"),
	})
}

// 登记、撤销及启动和 CLI 共用短锁。撤销时先停止接新单，再派完已接的单。
// 返回是否新写了就绪登记。旧进程退出时不能撤掉新进程的登记。
func updateWake(common string, ready []byte, retiring int) (bool, error) {
	dir := wakeDir(common)
	if retiring != 0 {
		if _, err := os.Stat(dir); err != nil {
			if os.IsNotExist(err) {
				return false, nil
			}
			return false, err
		}
	}
	lock, err := kit.Lock(filepath.Join(dir, "dispatch.lock"))
	if err != nil {
		return false, err
	}
	defer lock.Unlock()
	changed := false
	if retiring != 0 {
		if removed, err := withdrawReady(dir, retiring); err != nil || !removed {
			return false, err
		}
	} else if ready != nil {
		path := filepath.Join(dir, "ready.json")
		old, err := os.ReadFile(path)
		if err != nil && !os.IsNotExist(err) {
			return false, err
		}
		if !bytes.Equal(old, ready) {
			if err := kit.WriteAtomic(path, ready); err != nil {
				return false, err
			}
			changed = true
		}
	}
	return changed, startWaiting(common, filepath.Join(dir, "job.json"))
}

// 调用者持有 dispatch.lock。只撤掉指定进程自己的登记。
func withdrawReady(dir string, pid int) (bool, error) {
	path := filepath.Join(dir, "ready.json")
	data, err := os.ReadFile(path)
	if os.IsNotExist(err) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	var owner wakeOwner
	if err := kit.Decode(data, &owner); err != nil {
		return false, err
	}
	if owner.PID != pid {
		return false, nil
	}
	if err := os.Remove(path); err != nil {
		return false, err
	}
	return true, nil
}

// 请求只提供跟进目标。执行命令和程序路径由常驻程序自己决定。
func startWaiting(common, path string) error {
	data, err := os.ReadFile(path)
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		return err
	}
	var job wakeJob
	if err := kit.Decode(data, &job); err != nil {
		return err
	}
	if job.PID != 0 {
		return nil
	}
	args := []string{"-C", common, "queue", "run", "--background"}
	job.PID, err = kit.SpawnDetached("", args, common, filepath.Join(common, "aigit", "queue.log"))
	if err != nil {
		// 同一目标的待办不会重复写文件。让下一条命令能直接启动，
		// 保留 pid=0 供下一次定时核对接手。
		_, withdrawErr := withdrawReady(filepath.Dir(path), os.Getpid())
		return errors.Join(err, withdrawErr)
	}
	data, err = json.Marshal(job)
	if err != nil {
		return err
	}
	return kit.WriteAtomic(path, data)
}
