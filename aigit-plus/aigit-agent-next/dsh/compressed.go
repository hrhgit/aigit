package dsh

import (
	"bufio"
	"errors"
	"io"
	"os"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/klauspost/compress/zstd"
)

// 压缩记录只能顺着读，只留下请求的末尾几条。正在追加的末行还不算一条。
func packedTail(path string, n int) ([]host.Item, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer func() { _ = f.Close() }()
	decoder, err := zstd.NewReader(f, zstd.WithDecoderConcurrency(1))
	if err != nil {
		return nil, err
	}
	defer decoder.Close()
	reader := bufio.NewReader(decoder)
	var items []host.Item
	for {
		line, err := reader.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			return items, nil
		}
		if err != nil {
			return nil, err
		}
		items = append(items, historyItems(line)...)
		if len(items) > n {
			items = items[len(items)-n:]
		}
	}
}
