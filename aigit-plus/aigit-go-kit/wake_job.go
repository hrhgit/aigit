package kit

import (
	"bytes"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
)

// WakeOwner 是接手请求的服务身份与本地配置。换版交接时只撤自己的登记。
type WakeOwner struct {
	PID      int    `json:"pid"`
	Exe      string `json:"exe"`
	Global   string `json:"global"`
	NoSystem string `json:"nosystem"`
	Home     string `json:"home"`
	XDG      string `json:"xdg"`
}

// WakeJob 按目标合并。PID 为零表示待启动，非零表示已交给该进程。
type WakeJob struct {
	Key string `json:"key"`
	PID int    `json:"pid"`
}

// UpdateWake 按 wake-v1 约定和 CLI 共用交接锁。ready 登记服务，retiring
// 撤销指定进程的登记。两者都不指定时只接手待办。launch 启动后立即返回进程号，
// 具体工作放到交接锁外做。撤销时先停止接新单，再派完已接的单。
// 返回是否新写了就绪登记。旧进程退出时不能撤掉新进程的登记。
func UpdateWake(dir string, ready *WakeOwner, retiring int, launch func() (int, error)) (bool, error) {
	var registration []byte
	if ready != nil {
		var err error
		registration, err = json.Marshal(ready)
		if err != nil {
			return false, err
		}
	}
	if retiring != 0 {
		if _, err := os.Stat(dir); err != nil {
			if os.IsNotExist(err) {
				return false, nil
			}
			return false, err
		}
	}
	lock, err := Lock(filepath.Join(dir, "dispatch.lock"))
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
		if !bytes.Equal(old, registration) {
			if err := WriteAtomic(path, registration); err != nil {
				return false, err
			}
			changed = true
		}
	}
	return changed, startWaiting(filepath.Join(dir, "job.json"), launch)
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
	var owner WakeOwner
	if err := Decode(data, &owner); err != nil {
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
func startWaiting(path string, launch func() (int, error)) error {
	data, err := os.ReadFile(path)
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		return err
	}
	var job WakeJob
	if err := Decode(data, &job); err != nil {
		return err
	}
	if job.PID != 0 {
		return nil
	}
	job.PID, err = launch()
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
	return WriteAtomic(path, data)
}
