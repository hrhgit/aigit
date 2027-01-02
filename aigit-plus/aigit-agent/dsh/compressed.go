package dsh

import (
	"bufio"
	"errors"
	"io"
	"os"
	"slices"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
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
		items = append(items, historyItems(line).Items...)
		if len(items) > n {
			items = items[len(items)-n:]
		}
	}
}

// 历史归档不可再追加，读过一次后留着游标，等服务知道会话结束时结算已有内容。
func packedOutputs(path string, query host.OutputQuery) (host.OutputPage, error) {
	page := host.OutputPage{Before: []host.OutputText{}, After: []host.OutputText{}}
	if query.Cursor != nil {
		if query.Cursor.Source != path {
			return page, kit.Errorf("history_changed", "原会话记录的位置已变化")
		}
		page.AnchorAt, page.Cursor = query.Cursor.AnchorAt, query.Cursor
		return page, nil
	}
	f, err := os.Open(path)
	if err != nil {
		return page, err
	}
	defer func() { _ = f.Close() }()
	decoder, err := zstd.NewReader(f, zstd.WithDecoderConcurrency(1))
	if err != nil {
		return page, err
	}
	defer decoder.Close()
	reader := bufio.NewReader(decoder)

	prior := []host.OutputText{}
	var anchorAt *int64
	found := false
	for {
		raw, err := reader.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return page, err
		}
		row := historyItems(raw)
		if !found {
			switch {
			case query.Mark != "":
				heard := recorded(raw)
				found = !heard.Queued && slices.ContainsFunc(heard.Heard, func(text string) bool {
					return strings.Contains(text, query.Mark)
				})
				if found && !heard.At.IsZero() {
					at := heard.At.UnixMilli()
					anchorAt = &at
				}
			case !row.At.IsZero() && row.At.UnixMilli() >= query.At:
				found = true
				at := query.At
				anchorAt = &at
			}
			if !found {
				prior = append(prior, row.Outputs()...)
				if extra := len(prior) - query.Count; extra > 0 {
					prior = slices.Delete(prior, 0, extra)
				}
				continue
			}
			page.Before = prior
		}
		page.After = append(page.After, row.Outputs()...)
		if len(page.After) >= query.Count {
			page.After = page.After[:query.Count]
			break
		}
	}
	if query.Mark == "" && !found {
		found = true
		at := query.At
		anchorAt, page.Before = &at, prior
	}
	page.AnchorAt = anchorAt
	if len(page.After) < query.Count {
		page.Cursor = &host.OutputCursor{Source: path, AnchorAt: anchorAt, Collected: len(page.After)}
	}
	return page, nil
}
