package codex

import (
	"bufio"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"math/rand/v2"
	"net/http"
)

// Codex app-server 说 WebSocket。只用到本机上一问一答的文字消息，写这几十行就够，不另加依赖。

// maxMessage 是一条消息最大多少。
const maxMessage = 16 << 20

func handshake(w io.Writer, in *bufio.Reader) error {
	// 固定的 key 就行：它只用来证明对面懂 WebSocket，不是口令。
	_, err := io.WriteString(w, "GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"+
		"Sec-WebSocket-Key: YWlnaXQtYWdlbnQtbmV4dA==\r\nSec-WebSocket-Version: 13\r\n\r\n")
	if err != nil {
		return err
	}
	got, err := http.ReadResponse(in, nil)
	if err != nil {
		return err
	}
	if got.StatusCode != http.StatusSwitchingProtocols {
		return fmt.Errorf("app-server 不接受连接：%s", got.Status)
	}
	return nil
}

const (
	opText  = 1
	opClose = 8
	opPing  = 9
	opPong  = 10
)

func writeMessage(w io.Writer, data []byte) error { return writeFrame(w, opText, data) }

func writeFrame(w io.Writer, op byte, data []byte) error {
	frame := []byte{0x80 | op}
	switch n := len(data); {
	case n < 126:
		frame = append(frame, 0x80|byte(n))
	case n < 1<<16:
		frame = binary.BigEndian.AppendUint16(append(frame, 0x80|126), uint16(n))
	default:
		frame = binary.BigEndian.AppendUint64(append(frame, 0x80|127), uint64(n))
	}
	// 协议要求客户端打乱内容。
	var mask [4]byte
	binary.BigEndian.PutUint32(mask[:], rand.Uint32())
	frame = append(frame, mask[:]...)
	for i, b := range data {
		frame = append(frame, b^mask[i%4])
	}
	_, err := w.Write(frame)
	return err
}

// readMessage 读一条完整的文字消息，顺手应答 ping。
func readMessage(w io.Writer, in *bufio.Reader) ([]byte, error) {
	var whole []byte
	for {
		var head [2]byte
		if _, err := io.ReadFull(in, head[:]); err != nil {
			return nil, err
		}
		size := uint64(head[1] & 0x7f)
		var long [8]byte
		switch size {
		case 126:
			if _, err := io.ReadFull(in, long[6:]); err != nil {
				return nil, err
			}
			size = binary.BigEndian.Uint64(long[:])
		case 127:
			if _, err := io.ReadFull(in, long[:]); err != nil {
				return nil, err
			}
			size = binary.BigEndian.Uint64(long[:])
		}
		if size > maxMessage || head[1]&0x80 != 0 {
			return nil, errors.New("app-server 发来的消息不对")
		}
		data := make([]byte, size)
		if _, err := io.ReadFull(in, data); err != nil {
			return nil, err
		}
		switch head[0] & 0x0f {
		case opClose:
			return nil, io.EOF
		case opPing:
			if err := writeFrame(w, opPong, data); err != nil {
				return nil, err
			}
		case opPong:
		default:
			if whole = append(whole, data...); len(whole) > maxMessage {
				return nil, errors.New("app-server 发来的消息太长")
			}
			if head[0]&0x80 != 0 {
				return whole, nil
			}
		}
	}
}
