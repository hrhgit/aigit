package main

import (
	"bytes"
	"encoding/binary"
	"errors"
	"os"
	"slices"
	"syscall"
	"unsafe"
)

// macOS 的 proc_info 系统调用是 libproc 的底层接口。下面的布局来自 sys/proc_info.h。
// 用纯 Go 调用，保留发行包 CGO_ENABLED=0 的构建方式。
const (
	listPIDs    = 1
	pidInfo     = 2
	fdInfo      = 3
	uidOnly     = 4
	listFDs     = 1
	bsdInfo     = 3
	regionPath  = 8
	vnodePath   = 9
	pidPath     = 11
	vnodeFDPath = 2
	vnode       = 1
	zombie      = 5
)

type bsd struct {
	Flags, Status, Exit, PID, PPID uint32
	IDs                            [7]uint32
	Name                           [48]byte
	Fields                         [6]uint32
	Start, Micros                  uint64
}

type vnodeInfo struct {
	Info [152]byte
	Path [1024]byte
}

type region struct {
	Info          [80]byte
	Address, Size uint64
	File          vnodeInfo
}

type fdPath struct {
	Info [24]byte
	File vnodeInfo
}

func procInfo(call, id, flavor, arg uintptr, buf []byte) (int, error) {
	size, _, errno := syscall.Syscall6(syscall.SYS_PROC_INFO, call, id, flavor, arg, uintptr(unsafe.Pointer(unsafe.SliceData(buf))), uintptr(len(buf)))
	if errno != 0 {
		return 0, errno
	}
	return int(size), nil
}

func readInfo[T any](call, id, flavor, arg uintptr, into *T) error {
	buf := unsafe.Slice((*byte)(unsafe.Pointer(into)), unsafe.Sizeof(*into))
	size, err := procInfo(call, id, flavor, arg, buf)
	if err == nil && size != len(buf) {
		return unavailable
	}
	return err
}

func listInfo(call, id, flavor uintptr) ([]byte, error) {
	size, err := procInfo(call, id, flavor, 0, nil)
	if err != nil {
		return nil, err
	}
	if call == listPIDs {
		size = max(size+256, 1024)
	}
	for size > 0 {
		buf := make([]byte, size)
		n, err := procInfo(call, id, flavor, 0, buf)
		if err != nil {
			return nil, err
		}
		if n < size {
			return buf[:n], nil
		}
		size *= 2
	}
	return nil, nil
}

func path(buf []byte) *string {
	raw, _, _ := bytes.Cut(buf, []byte{0})
	if len(raw) == 0 {
		return nil
	}
	text := string(raw)
	return &text
}

func mapped(pid uintptr, files map[string]bool) error {
	var address uintptr
	for {
		var info region
		err := readInfo(pidInfo, pid, regionPath, address, &info)
		if errors.Is(err, syscall.EINVAL) {
			return nil
		}
		if err != nil {
			return err
		}
		if name := path(info.File.Path[:]); name != nil {
			files[*name] = true
		}
		next := uintptr(info.Address + info.Size)
		if next <= address {
			return unavailable
		}
		address = next
	}
}

func opened(pid uintptr, files map[string]bool, probe bool) error {
	fds, err := listInfo(pidInfo, pid, listFDs)
	if err != nil {
		return err
	}
	var failure error
	for len(fds) >= 8 {
		fd, kind := binary.NativeEndian.Uint32(fds), binary.NativeEndian.Uint32(fds[4:])
		fds = fds[8:]
		if kind != vnode {
			continue
		}
		var info fdPath
		err := readInfo(fdInfo, pid, vnodeFDPath, uintptr(fd), &info)
		if errors.Is(err, syscall.EBADF) {
			continue
		}
		if errors.Is(err, syscall.ESRCH) {
			return err
		}
		if err != nil {
			failure = err
			continue
		}
		name := path(info.File.Path[:])
		if name == nil {
			failure = denied
			continue
		}
		if probe {
			return nil
		}
		files[*name] = true
	}
	return failure
}

func probe() error {
	pid := uintptr(os.Getpid())
	var info bsd
	if err := readInfo(pidInfo, pid, bsdInfo, 0, &info); err != nil {
		return err
	}
	var dirs [2]vnodeInfo
	if err := readInfo(pidInfo, pid, vnodePath, 0, &dirs); err != nil {
		return err
	}
	if path(dirs[0].Path[:]) == nil {
		return unsupported
	}
	files := map[string]bool{}
	if err := mapped(pid, files); err != nil {
		return err
	}
	if len(files) == 0 {
		return unsupported
	}
	return opened(pid, files, true)
}

func readProcess(pid uintptr) (process, bool, error) {
	var info bsd
	if err := readInfo(pidInfo, pid, bsdInfo, 0, &info); err != nil {
		return process{}, false, err
	}
	if info.Status == zombie {
		return process{}, false, syscall.ESRCH
	}
	p := process{PID: uint32(pid), PPID: info.PPID, Start: int64(info.Start)}
	var exe [4096]byte
	// PROC_PIDPATHINFO 成功时返回 0，路径由 NUL 结尾。
	_, exeErr := procInfo(pidInfo, pid, pidPath, 0, exe[:])
	if exeErr == nil {
		p.Exe = path(exe[:])
	}
	var dirs [2]vnodeInfo
	cwdErr := readInfo(pidInfo, pid, vnodePath, 0, &dirs)
	if cwdErr == nil {
		p.Cwd = path(dirs[0].Path[:])
	}
	files := map[string]bool{}
	fdErr := opened(pid, files, false)
	mapErr := mapped(pid, files)
	for _, err := range []error{exeErr, cwdErr, fdErr, mapErr} {
		if errors.Is(err, syscall.ESRCH) {
			return process{}, false, err
		}
	}
	for name := range files {
		p.Files = append(p.Files, name)
	}
	slices.Sort(p.Files)
	return p, p.Exe == nil || p.Cwd == nil || fdErr != nil || mapErr != nil, nil
}

func snapshot(uid uint32) (processTable, error) {
	var table processTable
	ids, err := listInfo(listPIDs, uidOnly, uintptr(uid))
	if err != nil {
		return table, err
	}
	for len(ids) >= 4 {
		pid := binary.NativeEndian.Uint32(ids)
		ids = ids[4:]
		p, incomplete, err := readProcess(uintptr(pid))
		if errors.Is(err, syscall.ESRCH) {
			continue
		}
		if err != nil || incomplete {
			table.Skipped++
		}
		if err == nil {
			table.Procs = append(table.Procs, p)
		}
	}
	return table, nil
}

func isWSL() bool { return false }
