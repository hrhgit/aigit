package kit

import "golang.org/x/sys/windows"

func Stamp(path string) (FileStamp, error) {
	name, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return FileStamp{}, err
	}
	handle, err := windows.CreateFile(name, 0, windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE|windows.FILE_SHARE_DELETE, nil, windows.OPEN_EXISTING, windows.FILE_FLAG_BACKUP_SEMANTICS, 0)
	if err != nil {
		return FileStamp{}, err
	}
	defer func() { _ = windows.CloseHandle(handle) }()
	var info windows.ByHandleFileInformation
	if err = windows.GetFileInformationByHandle(handle, &info); err != nil {
		return FileStamp{}, err
	}
	combine := func(hi, lo uint32) uint64 { return uint64(hi)<<32 | uint64(lo) }
	id := FileIdentity{uint64(info.VolumeSerialNumber), combine(info.FileIndexHigh, info.FileIndexLow)}
	return FileStamp{id, combine(info.FileSizeHigh, info.FileSizeLow), combine(info.LastWriteTime.HighDateTime, info.LastWriteTime.LowDateTime)}, nil
}
