package main

import (
	"math/bits"
	"time"
)

// niceAfter 跑得越久 CPU 越少，别人不要时照样全速。前 10 秒是平常的优先级，之后时长每翻
// 一倍降一级，一级约少分 1.5 倍。数值从哪来见 docs/plan-native/test-scheduling.md。
func niceAfter(elapsed time.Duration) int {
	level := bits.Len64(uint64(elapsed/(10*time.Second))+1) - 1
	return min(level*2, 19)
}
