package kit

import (
	"errors"
	"math"
	"os"

	"golang.org/x/sys/windows"
)

// lock 拿排他锁。wait 是假时被占着就给出假。
func lock(file *os.File, wait bool) (bool, error) {
	how := uint32(windows.LOCKFILE_EXCLUSIVE_LOCK)
	if !wait {
		how |= windows.LOCKFILE_FAIL_IMMEDIATELY
	}
	err := windows.LockFileEx(windows.Handle(file.Fd()), how, 0, math.MaxUint32, math.MaxUint32, new(windows.Overlapped))
	if errors.Is(err, windows.ERROR_LOCK_VIOLATION) {
		return false, nil
	}
	return err == nil, err
}

func unlock(file *os.File) error {
	return windows.UnlockFileEx(windows.Handle(file.Fd()), 0, math.MaxUint32, math.MaxUint32, new(windows.Overlapped))
}

func busy(err error) bool {
	return errors.Is(err, windows.ERROR_SHARING_VIOLATION) || errors.Is(err, windows.ERROR_ACCESS_DENIED)
}

func exeStamp(path string, info os.FileInfo) (fileStamp, bool) {
	file, err := os.Open(path)
	if err != nil {
		return fileStamp{}, false
	}
	defer func() { _ = file.Close() }()
	var st windows.ByHandleFileInformation
	if windows.GetFileInformationByHandle(windows.Handle(file.Fd()), &st) != nil {
		return fileStamp{}, false
	}
	index := uint64(st.FileIndexHigh)<<32 | uint64(st.FileIndexLow)
	modified := int64(st.LastWriteTime.HighDateTime)<<32 | int64(st.LastWriteTime.LowDateTime)
	return fileStamp{fileID{uint64(st.VolumeSerialNumber), index}, info.Size(), modified}, true
}

func ProcessAlive(pid int) bool {
	if pid <= 0 {
		return false
	}
	handle, err := windows.OpenProcess(windows.SYNCHRONIZE, false, uint32(pid))
	if err != nil {
		return errors.Is(err, windows.ERROR_ACCESS_DENIED)
	}
	defer func() { _ = windows.CloseHandle(handle) }()
	state, err := windows.WaitForSingleObject(handle, 0)
	return err == nil && state == uint32(windows.WAIT_TIMEOUT)
}
