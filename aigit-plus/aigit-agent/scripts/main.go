// aigit-agent-scripts 是运行规则脚本的进程，由底座启动，和它放在同一个目录。
// 单独成一个程序，是因为脚本引擎让程序大一倍、启动慢五毫秒，底座和命令行不该跟着付。
package main

import (
	"fmt"
	"os"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/script"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/buildinfo"
)

func main() {
	if line, ok := buildinfo.Reply("aigit-agent-scripts", os.Args[1:]); ok {
		fmt.Println(line)
		return
	}
	if err := script.Run(os.Stdin, os.Stdout); err != nil {
		_, _ = os.Stderr.WriteString(err.Error() + "\n")
		os.Exit(1)
	}
}
