package kit

import (
	"hash/fnv"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
)

func HomeDir() string {
	if dir := os.Getenv("HOME"); dir != "" {
		return dir
	}
	if runtime.GOOS == "windows" {
		drive, path := os.Getenv("HOMEDRIVE"), os.Getenv("HOMEPATH")
		if drive != "" && path != "" && isDir(drive+path) {
			return drive + path
		}
		return os.Getenv("USERPROFILE")
	}
	return ""
}

func DirKey(dir string) string {
	if abs, err := filepath.Abs(dir); err == nil {
		dir = abs
	}
	return realPath(dir)
}

// InvokedExe 保留启动时经过的 current 链接，先核实它确实指向自己。
func InvokedExe() (string, error) {
	real, err := os.Executable()
	if err != nil {
		return "", err
	}
	path, err := exec.LookPath(os.Args[0])
	if err != nil {
		return real, nil
	}
	path, err = filepath.Abs(path)
	if err == nil {
		a, ea := os.Stat(path)
		b, eb := os.Stat(real)
		if ea == nil && eb == nil && os.SameFile(a, b) {
			return path, nil
		}
	}
	return real, nil
}

// PluginLauncher 只认本包的 current/bin/同名入口，供登录服务长期使用。
func PluginLauncher() (string, error) {
	path := os.Getenv("AIGIT_PLUGIN_LAUNCHER")
	real, err := os.Executable()
	bin := filepath.Dir(path)
	current := filepath.Dir(bin)
	actual := filepath.Dir(real)
	if err == nil && filepath.IsAbs(path) && filepath.Base(path) == filepath.Base(real) &&
		filepath.Base(bin) == "bin" && filepath.Base(actual) == "bin" && filepath.Base(current) == "current" &&
		DirKey(filepath.Dir(current)) == DirKey(filepath.Dir(filepath.Dir(actual))) {
		if info, err := os.Stat(path); err == nil && info.Mode().IsRegular() {
			return path, nil
		}
	}
	return InvokedExe()
}

type ExeWatch struct {
	path   string
	stamp  os.FileInfo
	digest uint64
}

func fileDigest(path string) (uint64, error) {
	f, err := os.Open(path)
	if err != nil {
		return 0, err
	}
	defer func() { _ = f.Close() }()
	hash := fnv.New64a()
	_, err = io.Copy(hash, f)
	return hash.Sum64(), err
}

func WatchExe() *ExeWatch {
	path, err := InvokedExe()
	if err != nil {
		return nil
	}
	return watchPath(path)
}

func watchPath(path string) *ExeWatch {
	stamp, err := os.Stat(path)
	if err != nil {
		return nil
	}
	digest, err := fileDigest(path)
	if err != nil {
		return nil
	}
	return &ExeWatch{path, stamp, digest}
}

// Changed 只在文件身份或时间有变时才读内容。换链接过程中暂时读不到就继续运行。
func (w *ExeWatch) Changed() bool {
	if w == nil {
		return false
	}
	info, err := os.Stat(w.path)
	if err != nil {
		return false
	}
	if info.Size() != w.stamp.Size() {
		return true
	}
	if info.ModTime().Equal(w.stamp.ModTime()) && os.SameFile(info, w.stamp) {
		return false
	}
	digest, err := fileDigest(w.path)
	return err == nil && digest != w.digest
}

// Handoff 等调用方收完子进程并放锁后沿原入口交接。Unix 保留进程号。
func (w *ExeWatch) Handoff() error {
	if err := replace(w.path); err != nil {
		return Errorf("handoff", "交接给 %s 失败：%v", w.path, SystemError(err))
	}
	return nil
}
