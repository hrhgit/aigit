package kit

// FileStamp 和 Rust 插件共用同一份缓存。整份替换后即使长度和时间相同，文件身份也会改变。
type FileStamp struct {
	ID       FileIdentity `json:"id"`
	Len      uint64       `json:"len"`
	Modified uint64       `json:"modified"`
}

type FileIdentity struct {
	A uint64 `json:"a"`
	B uint64 `json:"b"`
}
