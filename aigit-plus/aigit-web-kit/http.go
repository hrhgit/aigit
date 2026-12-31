package webkit

import (
	"bufio"
	"fmt"
	"io"
	"net"
	"net/http"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"github.com/hrhgit/aigit/aigit-plus/aigit-web-kit/page"
)

const LocalOnly = "只答本机的名字（127.0.0.1、localhost）"

// Resource 是一份静态页面或脚本资源。
type Resource struct {
	Mime string
	Body string
}

// WorkAssets 返回工作记录页共用的三个静态资源路径与内容。
func WorkAssets() map[string]Resource {
	return map[string]Resource{
		"/":         {"text/html", page.WorkHTML},
		"/work.css": {"text/css", page.BaseCSS + page.WorkCSS},
		"/work.js":  {"text/javascript", page.WorkJS},
	}
}

// LocalHost 校验 Host 头仅指向本机回环名称或地址，防范 DNS 重绑定。
func LocalHost(host string) bool {
	name, port, err := net.SplitHostPort(host)
	if err != nil {
		name = strings.TrimSuffix(strings.TrimPrefix(host, "["), "]")
		if name != host && host != "["+name+"]" {
			return false
		}
	} else if port == "" || strings.Trim(port, "0123456789") != "" {
		return false
	}
	return strings.EqualFold(name, "localhost") || name == "127.0.0.1" || name == "::1" && strings.HasPrefix(host, "[")
}

// ReadRequest 在单条连接上读取一个有大小和时限约束的 HTTP 请求。
func ReadRequest(conn net.Conn) (*http.Request, []byte, error) {
	_ = conn.SetReadDeadline(time.Now().Add(10 * time.Second))
	const maxHead, maxBody = 16 << 10, 64 << 10
	limited := &io.LimitedReader{R: conn, N: maxHead}
	req, err := http.ReadRequest(bufio.NewReader(limited))
	if err != nil {
		return nil, nil, err
	}
	if req.ContentLength < 0 || req.ContentLength > maxBody {
		return nil, nil, kit.Errorf("http", "请求体过大或长度未知")
	}
	limited.N = maxBody
	body, err := io.ReadAll(req.Body)
	if err != nil {
		return nil, nil, err
	}
	_ = req.Body.Close()
	_ = conn.SetReadDeadline(time.Time{})
	return req, body, nil
}

// Respond 写出带统一安全响应头的单次 HTTP/1.1 回答。
func Respond(conn net.Conn, status int, mime, body string) {
	_, _ = fmt.Fprintf(conn, "HTTP/1.1 %d %s\r\nContent-Type: %s; charset=utf-8\r\nContent-Length: %d\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: frame-ancestors 'none'\r\nConnection: close\r\n\r\n%s", status, http.StatusText(status), mime, len(body), body)
}

// Send 设置写超时并写出单次 HTTP 回答。
func Send(conn net.Conn, status int, mime, body string) {
	_ = conn.SetWriteDeadline(time.Now().Add(30 * time.Second))
	Respond(conn, status, mime, body)
}

// Busy 在连接数达到上限时礼貌回 503 并关闭连接。
func Busy(conn net.Conn) {
	defer func() { _ = conn.Close() }()
	_ = conn.SetWriteDeadline(time.Now().Add(time.Second))
	Respond(conn, 503, "application/json", `{"ok":false,"error":"busy","message":"连接数已满"}`)
	_ = conn.SetReadDeadline(time.Now().Add(100 * time.Millisecond))
	_, _ = conn.Read(make([]byte, 512))
}
