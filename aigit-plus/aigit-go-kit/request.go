package kit

import (
	"os"
	"path/filepath"
	"sync"
)

// 目录和身份决定请求交给哪个中心、由谁发出。命令路径也可能随调用改变。
type streamKey struct {
	dir, program, agent string
	hasAgent            bool
}

type sharedStream struct {
	sync.Mutex
	stream Stream
}

var requests = make(map[streamKey]*sharedStream)
var requestsMu sync.Mutex

// Request 在一次插件运行内复用 aigit request --stream。不同流之间可以并行。
func Request(dir string, request map[string]any, into any) error {
	if !filepath.IsAbs(dir) {
		cwd, err := os.Getwd()
		if err != nil {
			return Errorf("aigit", "无法确定工作目录：%v", err)
		}
		// 保留符号链接后的 ..，交给操作系统解析。
		if dir == "" || dir == "." {
			dir = cwd
		} else {
			dir = cwd + string(filepath.Separator) + dir
		}
	}
	agent, present := os.LookupEnv("AIGIT_AGENT")
	key := streamKey{dir, aigitProgram(), agent, present}
	requestsMu.Lock()
	slot := requests[key]
	if slot == nil {
		slot = &sharedStream{stream: Stream{Dir: dir, shared: &key}}
		requests[key] = slot
	}
	requestsMu.Unlock()
	// 同一条流从发送到读完回答只交给一个调用方。
	slot.Lock()
	defer slot.Unlock()
	return slot.stream.Ask(request, into)
}

func closeRequests() {
	closeObjectReaders()
	configTables.Clear()
	requestsMu.Lock()
	if len(requests) == 0 {
		requestsMu.Unlock()
		return
	}
	streams := requests
	requests = make(map[streamKey]*sharedStream)
	requestsMu.Unlock()
	for _, slot := range streams {
		slot.Lock()
		slot.stream.Close()
		slot.Unlock()
	}
}

func exitPlugin(code int) {
	closeRequests()
	os.Exit(code)
}
