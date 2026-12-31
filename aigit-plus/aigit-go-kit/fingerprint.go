package kit

import "os"

// 常驻服务写进状态文件的程序身份，字段和单位同 Rust platform::ExeFingerprint。
type fileID struct {
	A uint64 `json:"a"`
	B uint64 `json:"b"`
}
type fileStamp struct {
	ID       fileID `json:"id"`
	Len      int64  `json:"len"`
	Modified int64  `json:"modified"`
}
type ExeFingerprint struct {
	Stamp  fileStamp `json:"stamp"`
	Digest uint64    `json:"digest"`
}

func (w *ExeWatch) Fingerprint() *ExeFingerprint {
	if w == nil {
		return nil
	}
	stamp, ok := exeStamp(w.path, w.stamp)
	if !ok {
		return nil
	}
	return &ExeFingerprint{stamp, w.digest}
}

// CheckCurrent 按本次命令的入口比对，文件身份没变时不用读程序内容。
func (saved ExeFingerprint) CheckCurrent() (verified, outdated bool) {
	path, err := InvokedExe()
	if err != nil {
		return false, false
	}
	info, err := os.Stat(path)
	if err != nil {
		return false, false
	}
	if saved.Stamp.Len != info.Size() {
		return true, true
	}
	if stamp, ok := exeStamp(path, info); ok && saved.Stamp == stamp {
		return true, false
	}
	digest, err := fileDigest(path)
	return err == nil, err == nil && saved.Digest != digest
}
