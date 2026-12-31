package kit

import (
	"bufio"
	"io"
	"os/exec"
	"strings"
)

// TreeReader 用一个 git cat-file 按需查多个提交的树。调用方用完后关闭。
type TreeReader struct {
	cmd *exec.Cmd
	in  io.WriteCloser
	out *bufio.Reader
}

func (g *Git) OpenTrees() (*TreeReader, error) {
	cmd := gitCommand(g.CommonDir, []string{"cat-file", "--batch-check=%(objectname)"}, "GIT_DIR="+g.CommonDir)
	in, err := cmd.StdinPipe()
	if err != nil {
		return nil, err
	}
	out, err := cmd.StdoutPipe()
	if err != nil {
		_ = in.Close()
		return nil, err
	}
	if err := cmd.Start(); err != nil {
		return nil, err
	}
	return &TreeReader{cmd, in, bufio.NewReader(out)}, nil
}

func (r *TreeReader) Tree(commit string) (string, error) {
	if !ValidOID(commit) {
		return "", Errorf("git", "提交号无效：%s", commit)
	}
	if _, err := io.WriteString(r.in, commit+"^{tree}\n"); err != nil {
		return "", err
	}
	line, err := r.out.ReadString('\n')
	if err != nil {
		return "", err
	}
	tree := strings.TrimSpace(line)
	if !ValidOID(tree) {
		return "", Errorf("git", "无法读取 %s 的树：%s", commit, tree)
	}
	return tree, nil
}

func (r *TreeReader) Close() {
	_ = r.in.Close()
	_ = r.cmd.Wait()
}
