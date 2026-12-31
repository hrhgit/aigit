package kit

import (
	"bytes"
	"cmp"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"time"
	"unicode/utf8"
)

// 日志格式见 docs/plugins/logs.md，和 Rust 插件写的是同一种。只用来查问题，不能拿它做判断。

const (
	logDir     = "log"
	bareLogDir = "aigit-log"
	// 一份日志超过这么大就换成 .1，只留最近两份。
	maxLogBytes = 1 << 20
	// 同一句话停了这么久，就算这一阵过去了。
	quietMS = 10 * 60 * 1000
	// 同时记着多少句正在重复的话。
	maxRepeats = 64
	// 一条最多留这么长的话（字节）。
	maxLogText = 4000
	// plugin.log 里转记插件标准错误的行用这个错误码。
	relayedStderr = "subscriber_stderr"
)

// Level 是一条日志有多严重，大的更严重。
type Level int

const (
	LevelInfo  Level = iota // 正常的决定，比如这次为什么没落地
	LevelWarn               // 出了问题，但程序接着往下走
	LevelError              // 命令失败或程序崩溃
)

var levelNames = []string{"info", "warn", "error"}

func (l Level) String() string { return levelNames[l] }

// ParseLevel 读 info、warn、error。
func ParseLevel(name string) (Level, error) {
	i := slices.Index(levelNames, name)
	if i < 0 {
		return 0, Errorf("level", "写成 %s", strings.Join(levelNames, "、"))
	}
	return Level(i), nil
}

func (l Level) MarshalText() ([]byte, error) { return []byte(l.String()), nil }

func (l *Level) UnmarshalText(text []byte) (err error) {
	*l, err = ParseLevel(string(text))
	return err
}

// Row 是日志里的一条。字段只加不改。
type Row struct {
	TimeMS  uint64  `json:"time_ms"`
	Level   Level   `json:"level"`
	Program string  `json:"program"`
	Code    *string `json:"code,omitzero"`
	Text    string  `json:"text"`
	At      *string `json:"at,omitzero"`  // 代码里的位置
	Cmd     *string `json:"cmd,omitzero"` // 当时在跑的子命令
	Dir     *string `json:"dir,omitzero"`
	Agent   *string `json:"agent,omitzero"` // <宿主>/<会话>
	PID     uint32  `json:"pid" kit:"optional"`
	RanMS   uint64  `json:"ran_ms" kit:"optional"` // 程序启动后过了多少毫秒
	Count   *uint64 `json:"count,omitzero"`        // 一共出现了几次，没重复就不写
	LastMS  *uint64 `json:"last_ms,omitzero"`      // 最后一次出现的时间
}

// Last 是最后一次出现的时间。
func (r *Row) Last() uint64 {
	if r.LastMS != nil {
		return *r.LastMS
	}
	return r.TimeMS
}

func same[T comparable](a, b *T) bool { return a == b || a != nil && b != nil && *a == *b }

func (r *Row) repeats(other *Row) bool {
	return r.Level == other.Level && r.Text == other.Text &&
		same(r.Code, other.Code) && same(r.At, other.At) && same(r.Dir, other.Dir)
}

var logRun struct {
	program string
	started time.Time
	cmd     *string
	start   string // -C 给的目录
	probe   bool   // aigit settings 在试问有没有 settings 子命令
}

func beginLog(program string, args []string) {
	logRun.program, logRun.started = program, time.Now()
	logRun.cmd, logRun.start = loggedArgs(args)
	_, probing := os.LookupEnv("AIGIT_SETTINGS_PROBE")
	logRun.probe = probing && slices.Equal(args, []string{"settings", "--json"})
}

var plainWord = regexp.MustCompile(`^[A-Za-z0-9_][A-Za-z0-9_-]{0,39}$`)

// loggedArgs 给出子命令（最多两个词）和 -C 的目录。别的参数可能是用户写的话，不记。
func loggedArgs(args []string) (cmd *string, start string) {
	var words []string
	for i := 0; i < len(args) && len(words) < 2; i++ {
		switch arg := args[i]; {
		case arg == "-C":
			if i++; i < len(args) {
				start = args[i]
			}
		case plainWord.MatchString(arg):
			words = append(words, arg)
		case len(words) == 0 && strings.HasPrefix(arg, "-"):
		default:
			i = len(args)
		}
	}
	if len(words) > 0 {
		joined := strings.Join(words, " ")
		cmd = &joined
	}
	return cmd, start
}

func logFailed(e *Error) {
	if !logRun.probe {
		Log(LevelError, e.Code, e.Message)
	}
}

// Log 记到当前目录所在的仓库。没有中心就不记，写不进去就算了，不影响正事。
func Log(level Level, code, text string) {
	LogIn(cmp.Or(logRun.start, "."), level, code, text)
}

var fallbackLog string

// SetLogFallback 常驻程序启动时设置，找不到仓库时把日志写在这里。
func SetLogFallback(home string) { fallbackLog = filepath.Join(home, logDir) }

// LogBare 将传输和收件错误记在裸仓库下。
func LogBare(dir string) {
	logRun.start = dir
	fallbackLog = filepath.Join(dir, bareLogDir)
}

func LogIn(start string, level Level, code, text string) {
	git, err := Discover(start)
	dir, dest := start, fallbackLog
	if err == nil {
		dir = cmp.Or(git.WorkTree, git.CommonDir)
		if isDir(git.DataDir()) {
			dest = filepath.Join(git.DataDir(), logDir)
		}
	}
	if logRun.program == "" || dest == "" {
		return
	}
	row := Row{
		TimeMS: NowMS(), Level: level, Program: logRun.program, Text: tidy(text),
		Cmd: logRun.cmd, Dir: &dir,
		PID: uint32(os.Getpid()), RanMS: uint64(time.Since(logRun.started).Milliseconds()),
	}
	if code != "" {
		row.Code = &code
	}
	if agent := os.Getenv("AIGIT_AGENT"); strings.TrimSpace(agent) != "" {
		row.Agent = &agent
	}
	_ = appendLog(dest, row)
}

// tidy 去掉开头的程序名（另有一栏），过长的截断。
func tidy(text string) string {
	text = strings.TrimSpace(text)
	if i := strings.IndexAny(text, ":："); i > 0 {
		head := text[:i]
		if strings.HasPrefix(head, "aigit-") && !strings.Contains(head, " ") {
			_, size := utf8.DecodeRuneInString(text[i:])
			text = strings.TrimSpace(text[i+size:])
		}
	}
	if len(text) <= maxLogText {
		return text
	}
	end := maxLogText
	for !utf8.RuneStart(text[end]) {
		end--
	}
	return text[:end] + "…"
}

func appendLog(dir string, row Row) error {
	base := filepath.Join(dir, row.Program)
	path, repeatsPath := base+".jsonl", base+".repeats.json"
	held, err := tryLock(base+".lock", 50*time.Millisecond)
	if err != nil {
		return err
	}
	if held == nil {
		return writeRows(path, []Row{row}) // 等不到锁就直接追加，不合并重复
	}
	defer held.Unlock()
	repeats, rows := fold(readRepeats(repeatsPath), row)
	if len(rows) > 0 {
		if info, err := os.Stat(path); err == nil && info.Size() >= maxLogBytes {
			if err := rename(path, path+".1"); err != nil {
				return err
			}
		}
		if err := writeRows(path, rows); err != nil {
			return err
		}
	}
	data, err := json.Marshal(repeats)
	if err != nil {
		return err
	}
	return WriteAtomic(repeatsPath, data)
}

// writeRows 一次写完，和别的进程的行不会交错。
func writeRows(path string, rows []Row) error {
	var lines []byte
	for _, row := range rows {
		line, err := json.Marshal(row)
		if err != nil {
			return err
		}
		lines = append(append(lines, line...), '\n')
	}
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_APPEND, 0o666)
	if err != nil {
		return err
	}
	_, err = file.Write(lines)
	return cmp.Or(err, file.Close())
}

// fold 把新的一条并进正在重复的那些，给出更新后的和这次要写进日志的行。
func fold(repeats []Row, row Row) (live, out []Row) {
	for _, old := range repeats {
		if old.Last()+quietMS > row.TimeMS {
			live = append(live, old)
		} else if old.Count != nil {
			out = append(out, old)
		}
	}
	for i := range live {
		if live[i].repeats(&row) {
			count := uint64(2)
			if live[i].Count != nil {
				count = *live[i].Count + 1
			}
			live[i].Count, live[i].LastMS = &count, &row.TimeMS
			return live, out
		}
	}
	if len(live) >= maxRepeats {
		oldest := 0
		for i := range live {
			if live[i].Last() < live[oldest].Last() {
				oldest = i
			}
		}
		if live[oldest].Count != nil {
			out = append(out, live[oldest])
		}
		live = slices.Delete(live, oldest, oldest+1)
	}
	return append(live, row), append(out, row)
}

func readRepeats(path string) (rows []Row) {
	data, err := os.ReadFile(path)
	if err != nil || Decode(data, &rows) != nil {
		return nil
	}
	return rows
}

func readRows(path string) (rows []Row) {
	data, _ := os.ReadFile(path)
	for line := range bytes.Lines(bytes.ToValidUTF8(data, []byte("\uFFFD"))) {
		var row Row
		if Decode(line, &row) == nil {
			rows = append(rows, row)
		}
	}
	return rows
}

// HasLogs 看这个仓库有没有放日志的地方。
func (g *Git) HasLogs() bool {
	return isDir(g.DataDir()) || isDir(filepath.Join(g.CommonDir, bareLogDir))
}

// Logs 读仓库的全部日志，按最后出现的时间排好。读不懂的行跳过。只读，不建文件。
func (g *Git) Logs() []Row {
	if data := g.DataDir(); isDir(data) {
		return readLogs(filepath.Join(data, logDir), data)
	}
	return readLogs(filepath.Join(g.CommonDir, bareLogDir), "")
}

// readLogs 读各插件的日志，center 不空时加上 aigit 后台程序的 plugin.log 和 queue.log。
func readLogs(dir, center string) []Row {
	var rows []Row
	var own []string
	entries, _ := os.ReadDir(dir)
	for _, entry := range entries {
		name, path := entry.Name(), filepath.Join(dir, entry.Name())
		if program, found := strings.CutSuffix(name, ".repeats.json"); found {
			own = append(own, program)
			rows = append(rows, readRepeats(path)...)
		} else if strings.HasSuffix(name, ".jsonl") || strings.HasSuffix(name, ".jsonl.1") {
			rows = append(rows, readRows(path)...)
		}
	}
	if center != "" {
		for _, name := range []string{"plugin.log.1", "plugin.log", "queue.log.1", "queue.log"} {
			for _, row := range readRows(filepath.Join(center, name)) {
				// 插件写到标准错误的话，它自己有日志时已经记过一遍。
				if row.Code == nil || *row.Code != relayedStderr || !slices.Contains(own, row.Program) {
					rows = append(rows, row)
				}
			}
		}
	}
	return mergeRows(rows)
}

// mergeRows 处理先写了第一次、后来又补了总数的同一条：只留次数多的。
func mergeRows(rows []Row) []Row {
	type id struct {
		program string
		timeMS  uint64
		pid     uint32
		text    string
	}
	count := func(row *Row) uint64 {
		if row.Count == nil {
			return 0
		}
		return *row.Count
	}
	at := map[id]int{}
	var kept []Row
	for _, row := range rows {
		key := id{row.Program, row.TimeMS, row.PID, row.Text}
		if i, seen := at[key]; !seen {
			at[key] = len(kept)
			kept = append(kept, row)
		} else if count(&row) > count(&kept[i]) {
			kept[i] = row
		}
	}
	slices.SortFunc(kept, func(a, b Row) int {
		return cmp.Or(
			cmp.Compare(a.Last(), b.Last()), cmp.Compare(a.Program, b.Program),
			cmp.Compare(a.TimeMS, b.TimeMS), cmp.Compare(a.PID, b.PID), cmp.Compare(a.Text, b.Text))
	})
	return kept
}
