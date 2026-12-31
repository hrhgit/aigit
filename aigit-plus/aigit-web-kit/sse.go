package webkit

import (
	"fmt"
	"io"
	"net"
	"time"
)

const (
	SSEStart       = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-store\r\nX-Accel-Buffering: no\r\nConnection: keep-alive\r\n\r\nretry: 2000\n\n"
	SSEKeepalive   = 15 * time.Second
	SSEPing        = ": ping\n\n"
	HelloWorkFrame = "event: hello\ndata: {}\n\n"
)

func HelloSeqFrame(seq int64) string {
	return fmt.Sprintf("id: %d\nevent: hello\ndata: {\"seq\":%d}\n\n", seq, seq)
}

func EventFrame(seq int64, e Object) string {
	return fmt.Sprintf("id: %d\nevent: aigit\ndata: %s\n\n", seq, Encode(e))
}

func StateFrame(text string) string { return "event: state\ndata: " + text + "\n\n" }

func WorkFrame(rev int64) string { return fmt.Sprintf("event: work\ndata: {\"rev\":%d}\n\n", rev) }

func GapFrame(since int64, msg string) string {
	return "event: gap\ndata: " + Encode(Object{"since": since, "message": msg}) + "\n\n"
}

// WatchClose 在对端断开连接时关闭返回的通道。
func WatchClose(conn net.Conn) <-chan struct{} {
	closed := make(chan struct{})
	go func() {
		_, _ = io.Copy(io.Discard, conn)
		close(closed)
	}()
	return closed
}

// WriteSSE 设置写超时并写出一个 SSE 帧。
func WriteSSE(conn net.Conn, timeout time.Duration, frame string) bool {
	_ = conn.SetWriteDeadline(time.Now().Add(timeout))
	_, err := io.WriteString(conn, frame)
	return err == nil
}
